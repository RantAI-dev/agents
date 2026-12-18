import type {
  AdminImageCatalogEntryDto,
  AdminImageCatalogResponse,
  AdminImageSettingsDto,
} from "@rantai/api-client";
import { Button, Card, EmptyState, SelectMenu, Switch } from "@rantai/ui";
import { useEffect, useId, useState } from "react";
import { failureCopy, useResource } from "../../lib/resource";
import { useSaveStatus } from "../admin/saveStatus";
import { NoAccess, Skeleton } from "../admin/sections/LiveState";
import { SaveError, SaveIndicator } from "../admin/sections/SaveFeedback";
import {
  type AdminImageApi,
  type CapField as CapKey,
  capFromText,
  imageAdminWrites,
  moveInFallback,
} from "./imageAdmin";
import { costTierLabel } from "./proposalModel";
import "./images.css";

interface AdminImageState {
  catalog: AdminImageCatalogResponse;
  settings: AdminImageSettingsDto;
}

const ORDINALS = ["1st", "2nd", "3rd", "4th", "5th", "6th", "7th", "8th", "9th"];

function CapField({
  label,
  value,
  disabled,
  onSave,
}: {
  label: string;
  value: number | null | undefined;
  disabled: boolean;
  /** `null` clears the cap. */
  onSave: (n: number | null) => void;
}) {
  const id = useId();
  const [text, setText] = useState(value == null ? "" : String(value));
  useEffect(() => setText(value == null ? "" : String(value)), [value]);
  const commit = () => {
    const n = capFromText(text);
    setText(n === null ? "" : String(n));
    if (n !== (value ?? null)) onSave(n);
  };
  return (
    <label className="img-field" htmlFor={id}>
      <span className="img-field__label">{label}</span>
      <input
        id={id}
        className="img-input"
        inputMode="numeric"
        placeholder="No cap"
        value={text}
        disabled={disabled}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") commit();
        }}
      />
    </label>
  );
}

/** Which image models members may use, the default and fallback order, and the credit caps. */
export function ImageModelsCard({ api }: { api: AdminImageApi }) {
  const [res, reload] = useResource(async (): Promise<AdminImageState> => {
    const [catalog, settings] = await Promise.all([
      api.listAdminImageModels(),
      api.getAdminImageSettings(),
    ]);
    return { catalog, settings };
  }, api);
  const [state, setState] = useState<AdminImageState | null>(null);
  const save = useSaveStatus();
  const writes = imageAdminWrites(api);
  useEffect(() => {
    if (res.kind === "ready") setState(res.data);
  }, [res]);

  const saveModel = async (write: () => Promise<unknown>) => {
    if (await save.run(write)) reload();
  };
  const saveSettings = async (write: () => Promise<AdminImageSettingsDto>) => {
    const settings = await save.run(write);
    if (settings) setState((s) => (s ? { ...s, settings } : s));
  };

  const entries = state?.catalog.data ?? [];
  const enabled = entries.filter((e) => e.enabled && e.isEnabled);
  const enabledKeys = enabled.map((e) => e.key);
  const defaultKey = enabled.find((e) => e.isDefault)?.key;
  const order = (state?.settings.fallbackOrder ?? []).filter((k) => enabledKeys.includes(k));
  const setCap = (field: CapKey) => (n: number | null) =>
    void saveSettings(() => writes.setCap(field, n));

  return (
    <Card
      headingLevel="h2"
      title="Image models"
      description="Members can generate images in chat only with the models you turn on."
      actions={<SaveIndicator state={save.state} />}
    >
      <SaveError message={save.error} onDismiss={save.dismissError} />
      {!state && res.kind === "loading" ? (
        <Skeleton what="image models" />
      ) : !state && res.kind === "error" ? (
        res.reason === "forbidden" ? (
          <NoAccess icon="image" what="image models" />
        ) : (
          <div className="adm-alert" role="alert">
            <span>{failureCopy(res.reason)}</span>
            <Button size="sm" variant="ghost" onClick={reload}>
              Retry
            </Button>
          </div>
        )
      ) : state && entries.length === 0 ? (
        <EmptyState
          icon="image"
          title="No image models in this deployment"
          description="Image generation stays off until a provider is configured."
        />
      ) : state ? (
        <>
          {enabled.length === 0 ? (
            <output className="img-note">
              Image generation is off. Turn on a model below to let members create images in chat.
            </output>
          ) : (
            <div className="img-field img-default">
              <span className="img-field__label">Workspace default</span>
              <SelectMenu
                ariaLabel="Workspace default image model"
                value={defaultKey ?? ""}
                display={defaultKey ? undefined : "Choose a default"}
                options={enabled.map((e) => ({ value: e.key, label: e.displayName }))}
                disabled={save.saving}
                onChange={(key) => void saveModel(() => writes.setDefault(key))}
              />
            </div>
          )}
          <ul className="img-models" aria-label="Image models">
            {entries.map((e) => (
              <ModelRow
                key={e.key}
                entry={e}
                enabledCount={enabled.length}
                position={order.indexOf(e.key) + 1 || null}
                disabled={save.saving}
                onToggle={(on) => void saveModel(() => writes.setEnabled(e.key, on))}
                onPosition={(at) =>
                  void saveSettings(() =>
                    writes.setFallback(moveInFallback(order, e.key, at, enabledKeys)),
                  )
                }
              />
            ))}
          </ul>
          <div className="img-caps">
            <CapField
              label="Per-job cap (credits)"
              value={state.settings.perJobCreditCap}
              disabled={save.saving}
              onSave={setCap("perJobCreditCap")}
            />
            <CapField
              label="Monthly cap (credits)"
              value={state.settings.monthlyCreditCap}
              disabled={save.saving}
              onSave={setCap("monthlyCreditCap")}
            />
          </div>
        </>
      ) : null}
    </Card>
  );
}

function ModelRow({
  entry: e,
  enabledCount,
  position,
  disabled,
  onToggle,
  onPosition,
}: {
  entry: AdminImageCatalogEntryDto;
  enabledCount: number;
  /** 1-based place in the workspace fallback order; `null` when not a fallback. */
  position: number | null;
  disabled: boolean;
  onToggle: (on: boolean) => void;
  onPosition: (at: number | null) => void;
}) {
  const available = e.isEnabled;
  const on = e.enabled && available;
  const slots = Math.max(enabledCount, 1);
  return (
    <li className="img-model">
      <div>
        <span className="img-model__name">
          {e.displayName}
          <span className="img-model__meta">
            {[costTierLabel(e.costTier), e.isDefault && on ? "Default" : null]
              .filter(Boolean)
              .join(" · ")}
          </span>
        </span>
        <p className="img-model__note">
          {available ? e.strengthNote : "Not offered by this deployment."}
        </p>
      </div>
      <Switch
        className="img-model__control"
        checked={on}
        disabled={disabled || !available}
        label={`Allow ${e.displayName}`}
        onCheckedChange={onToggle}
      />
      {on ? (
        <div className="img-model__extra">
          <span>Fallback</span>
          <SelectMenu
            ariaLabel={`Fallback order for ${e.displayName}`}
            variant="inline"
            value={position === null ? "none" : String(position)}
            options={[
              { value: "none", label: "None" },
              ...ORDINALS.slice(0, slots).map((label, i) => ({ value: String(i + 1), label })),
            ]}
            disabled={disabled}
            onChange={(v) => onPosition(v === "none" ? null : Number(v))}
          />
        </div>
      ) : null}
    </li>
  );
}
