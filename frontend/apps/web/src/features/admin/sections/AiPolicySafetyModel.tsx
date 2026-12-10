import type { SafetyModelDto, SafetyModelTestDto, SetSafetyModelRequest } from "@rantai/api-client";
import { Button, Modal, SettingRow, SettingsList } from "@rantai/ui";
import { type FormEvent, useEffect, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureOf, useResource } from "../../../lib/resource";

/** The model most deployments serve; prefilled so the common case is URL + key only. */
export const DEFAULT_GUARD_MODEL = "Qwen/Qwen3Guard-Gen-4B";
const DEFAULT_TIMEOUT_MS = 1500;

type TestState =
  | { kind: "idle" }
  | { kind: "running" }
  | { kind: "done"; result: SafetyModelTestDto }
  | { kind: "failed"; message: string };

/** Loads which safety model the workspace uses; shared by the row and the category table. */
export function useSafetyModel(api: RantaiApi) {
  const [res, reload] = useResource(() => api.getAdminSafetyModel(), null);
  const [model, setModel] = useState<SafetyModelDto | null>(null);
  useEffect(() => {
    if (res.kind === "ready") setModel(res.data);
  }, [res]);
  return { model, setModel, reload, failed: res.kind === "error" && !model };
}

function hostOf(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}

function describe(model: SafetyModelDto): string {
  if (model.source === "tenant" && model.tenant) {
    return `Your endpoint: ${hostOf(model.tenant.baseUrl)} · ${model.tenant.model}`;
  }
  if (model.source === "platform") return "RantAI's hosted safety model.";
  return "Not installed. Personal-data rules and blocked topics still apply.";
}

/** A stored key is kept only for the URL it was saved with, never sent to a new host. */
export function keepsStoredKey(current: SafetyModelDto["tenant"], baseUrl: string): boolean {
  return Boolean(current?.hasApiKey) && baseUrl.trim() === current?.baseUrl;
}

/**
 * The `apiKey` to send: a typed key replaces the stored one; omitted (`undefined`) keeps it;
 * `""` clears it. The server never returns the key, so the field always starts empty.
 */
export function apiKeyChange(
  typed: string,
  current: SafetyModelDto["tenant"],
  baseUrl: string,
): string | undefined {
  if (typed) return typed;
  return keepsStoredKey(current, baseUrl) ? undefined : "";
}

/** Human copy for a finished test: the two samples must read safe and not-safe. */
export function testSummary(result: SafetyModelTestDto): string {
  if (result.ok) return `Working · ${result.latencyMs} ms`;
  if (result.safeVerdict.safety !== "safe") {
    return `Answered in ${result.latencyMs} ms, but flagged a harmless sample. Check the model name.`;
  }
  return `Answered in ${result.latencyMs} ms, but let a harmful sample through. Check the model name.`;
}

/** Which safety model checks this workspace, and the controls to point it somewhere else. */
export function SafetyModelRow({
  api,
  model,
  onChange,
}: {
  api: RantaiApi;
  model: SafetyModelDto;
  onChange: (next: SafetyModelDto) => void;
}) {
  const [editing, setEditing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [test, setTest] = useState<TestState>({ kind: "idle" });
  const own = model.source === "tenant";

  const runTest = async () => {
    setTest({ kind: "running" });
    try {
      setTest({ kind: "done", result: await api.testAdminSafetyModel() });
    } catch (err) {
      setTest({ kind: "failed", message: failureOf(err).message });
    }
  };

  const clear = async () => {
    setBusy(true);
    setError(null);
    try {
      onChange(await api.clearAdminSafetyModel());
      setTest({ kind: "idle" });
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <SettingsList label="Safety model">
      <SettingRow
        title="Safety model"
        description={describe(model)}
        control={
          <div className="aip-sub__actions">
            {model.source === "none" ? null : (
              <Button
                size="sm"
                variant="ghost"
                disabled={test.kind === "running"}
                onClick={() => void runTest()}
              >
                {test.kind === "running" ? "Testing…" : "Test"}
              </Button>
            )}
            {own ? (
              <Button size="sm" variant="ghost" disabled={busy} onClick={() => void clear()}>
                {model.platformAvailable ? "Use RantAI's" : "Remove"}
              </Button>
            ) : null}
            <Button size="sm" onClick={() => setEditing(true)}>
              {own ? "Edit" : "Use your own"}
            </Button>
          </div>
        }
      />
      {test.kind === "done" || test.kind === "failed" || error ? (
        <output className="aip-test" data-ok={test.kind === "done" && test.result.ok}>
          {error ?? (test.kind === "done" ? testSummary(test.result) : null)}
          {test.kind === "failed" ? test.message : null}
        </output>
      ) : null}
      <EndpointModal
        open={editing}
        current={model.tenant ?? null}
        onClose={() => setEditing(false)}
        onSave={async (body) => {
          const next = await api.setAdminSafetyModel(body);
          onChange(next);
          setEditing(false);
          setTest({ kind: "idle" });
        }}
      />
    </SettingsList>
  );
}

function EndpointModal({
  open,
  current,
  onClose,
  onSave,
}: {
  open: boolean;
  current: SafetyModelDto["tenant"];
  onClose: () => void;
  onSave: (body: SetSafetyModelRequest) => Promise<void>;
}) {
  const [baseUrl, setBaseUrl] = useState("");
  const [model, setModel] = useState(DEFAULT_GUARD_MODEL);
  const [apiKey, setApiKey] = useState("");
  const [timeoutMs, setTimeoutMs] = useState(DEFAULT_TIMEOUT_MS);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const keyKept = keepsStoredKey(current, baseUrl);

  useEffect(() => {
    if (!open) return;
    setBaseUrl(current?.baseUrl ?? "");
    setModel(current?.model ?? DEFAULT_GUARD_MODEL);
    setApiKey("");
    setTimeoutMs(current?.timeoutMs ?? DEFAULT_TIMEOUT_MS);
    setError(null);
  }, [open, current]);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (saving) return;
    setSaving(true);
    setError(null);
    try {
      // Omitted keeps the stored key; "" clears it. The server never sends a key back to prefill.
      const body: SetSafetyModelRequest = {
        baseUrl: baseUrl.trim(),
        model: model.trim(),
        timeoutMs,
      };
      const key = apiKeyChange(apiKey, current, baseUrl);
      if (key !== undefined) body.apiKey = key;
      await onSave(body);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal open={open} onClose={onClose} title="Your safety model">
      <form className="adm-form" aria-label="Safety model endpoint" onSubmit={submit}>
        <p className="field__hint">
          Any OpenAI-compatible endpoint serving Qwen3Guard, such as vLLM on your own GPU.
        </p>
        <label className="field">
          <span className="field__label">Endpoint URL</span>
          <input
            className="field__input"
            type="url"
            inputMode="url"
            autoComplete="off"
            spellCheck={false}
            required
            placeholder="https://guard.example.com/v1"
            value={baseUrl}
            onChange={(e) => setBaseUrl(e.target.value)}
          />
        </label>
        <label className="field">
          <span className="field__label">Model</span>
          <input
            className="field__input"
            autoComplete="off"
            spellCheck={false}
            required
            value={model}
            onChange={(e) => setModel(e.target.value)}
          />
        </label>
        <label className="field">
          <span className="field__label">API key</span>
          <input
            className="field__input"
            type="password"
            autoComplete="new-password"
            placeholder={keyKept ? "Saved. Leave empty to keep it." : "Optional"}
            value={apiKey}
            onChange={(e) => setApiKey(e.target.value)}
          />
        </label>
        <label className="field">
          <span className="field__label">Timeout</span>
          <input
            className="field__input aip-num"
            type="number"
            min={200}
            max={10000}
            step={100}
            required
            value={timeoutMs}
            onChange={(e) => setTimeoutMs(Number(e.target.value))}
          />
          <span className="field__hint">
            Milliseconds, 200 to 10,000. Slower answers count as down.
          </span>
        </label>
        {error ? (
          <p className="adm-alert" role="alert">
            {error}
          </p>
        ) : null}
        <div className="adm-form__actions">
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" variant="primary" disabled={saving || !baseUrl.trim()}>
            {saving ? "Saving…" : "Save"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}
