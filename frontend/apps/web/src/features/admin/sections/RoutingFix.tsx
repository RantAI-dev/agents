import type { RantaiApi, RouterEngine, RoutingPreview, RoutingTestCase } from "@rantai/api-client";
import { Button, Modal } from "@rantai/ui";
import { type FormEvent, useEffect, useState } from "react";
import {
  type DefaultAgent,
  MAX_EXAMPLE,
  isActive,
  pickedName,
  previewCopy,
  runErrorCopy,
  sourceCopy,
  uncheckedCopy,
} from "../routingTests";
import { testFailure } from "../routingTestsApi";

const POLL_MS = 1000;

/** Turn a missed test into an example for the agent that should have answered, checked first. */
export function RoutingFix({
  api,
  test,
  engine,
  agentName,
  fallback,
  cases,
  onClose,
  onAdded,
}: {
  api: RantaiApi;
  test: RoutingTestCase;
  engine: RouterEngine | null;
  agentName: string;
  fallback: DefaultAgent;
  cases: readonly RoutingTestCase[];
  onClose: () => void;
  onAdded: () => void;
}) {
  const [text, setText] = useState(test.message.slice(0, MAX_EXAMPLE));
  const [preview, setPreview] = useState<RoutingPreview | null>(null);
  const [busy, setBusy] = useState<"check" | "add" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const agentId = test.expected.agentId ?? "";
  const checking = isActive(preview ?? undefined);
  const activeId = checking ? (preview?.id ?? null) : null;

  useEffect(() => {
    if (!activeId) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const next = await api.getRoutingPreview(activeId);
        if (stopped) return;
        setPreview(next);
        if (!isActive(next)) return;
      } catch {
        // A missed poll is harmless: the check goes on and the next one catches up.
      }
      if (!stopped) timer = setTimeout(() => void poll(), POLL_MS);
    };
    timer = setTimeout(() => void poll(), POLL_MS);
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [api, activeId]);

  const close = () => {
    // Leaving mid-check would hold the workspace's one run slot for nobody.
    if (activeId) void api.cancelRoutingPreview(activeId).catch(() => undefined);
    onClose();
  };

  const check = async () => {
    setBusy("check");
    setError(null);
    setPreview(null);
    try {
      setPreview(
        await api.startRoutingPreview({
          agentId,
          text: text.trim(),
          sourceCaseId: test.id,
          ...(engine ? { engine } : {}),
        }),
      );
    } catch (err) {
      setError(testFailure(err));
    } finally {
      setBusy(null);
    }
  };

  const add = async () => {
    setBusy("add");
    setError(null);
    try {
      await api.createRoutingExample({ agentId, text: text.trim() });
      onAdded();
      onClose();
    } catch (err) {
      setError(testFailure(err));
      setBusy(null);
    }
  };

  const finished = preview !== null && !checking;
  // A check that failed to run says nothing about the example, so it is offered again.
  const done = finished && !preview.errorCode && preview.status !== "cancelled";
  const breaks = (preview?.summary?.broken ?? 0) > 0;
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (busy || checking || !text.trim()) return;
    void (done ? add() : check());
  };

  return (
    <Modal open onClose={close} title="Improve routing">
      <form className="rt-add" onSubmit={submit}>
        <label className="field">
          <span className="field__label">Example for {agentName}</span>
          <textarea
            className="field__input"
            rows={3}
            maxLength={MAX_EXAMPLE}
            value={text}
            disabled={busy !== null || checking}
            onChange={(e) => {
              setText(e.target.value);
              setPreview(null);
              setError(null);
            }}
          />
          <span className="field__hint">
            Auto sends messages like this to {agentName}. The agent's editors can see it, so leave
            out personal details.
          </span>
        </label>
        <div aria-live="polite">
          {checking && preview ? (
            <div className="rt-progress">
              <div className="rt-progress__main">
                <span>
                  {preview.status === "queued"
                    ? "Waiting to start…"
                    : `Checking ${preview.completedCases} of ${preview.totalCases} tests`}
                </span>
                <progress
                  max={Math.max(preview.totalCases, 1)}
                  value={preview.status === "queued" ? undefined : preview.completedCases}
                  aria-label="Check progress"
                />
              </div>
            </div>
          ) : null}
          {finished ? <PreviewResult preview={preview} cases={cases} fallback={fallback} /> : null}
          {error ? <p className="rt-note is-bad">{error}</p> : null}
        </div>
        <div className="rt-add__foot">
          <Button type="button" variant="ghost" onClick={close}>
            Cancel
          </Button>
          <Button
            type="submit"
            variant="primary"
            disabled={busy !== null || checking || !text.trim()}
          >
            {busy === "add"
              ? "Adding…"
              : done
                ? breaks
                  ? "Add anyway"
                  : "Add example"
                : busy === "check" || checking
                  ? "Checking…"
                  : "Check"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}

/** What the example changes: its own message first, then every other saved test. */
export function PreviewResult({
  preview,
  cases,
  fallback,
}: {
  preview: RoutingPreview;
  cases: readonly RoutingTestCase[];
  fallback: DefaultAgent;
}) {
  if (preview.errorCode) {
    const copy =
      preview.errorCode === "unavailable"
        ? `${preview.agentName ?? "That agent"} or the router isn't available anymore.`
        : runErrorCopy(preview.errorCode);
    return <p className="rt-note is-bad">{copy}</p>;
  }
  const source = sourceCopy(preview, fallback);
  const others = previewCopy(preview);
  const unchecked = uncheckedCopy(preview);
  return (
    <div className="rt-preview">
      {source ? <strong data-tone={source.tone}>{source.label}</strong> : null}
      <strong data-tone={others.tone}>{others.label}</strong>
      {preview.changes.length > 0 ? (
        <ul>
          {preview.changes.map((c) => (
            <li key={c.caseId} data-kind={c.kind}>
              <b>{c.kind === "fixed" ? "Fixes" : "Breaks"}</b>{" "}
              {cases.find((t) => t.id === c.caseId)?.message ?? "A deleted test"}
              <span>
                {pickedName(c.before, fallback)} → {pickedName(c.after, fallback)}
              </span>
            </li>
          ))}
        </ul>
      ) : null}
      {unchecked ? <p>{unchecked}</p> : null}
    </div>
  );
}
