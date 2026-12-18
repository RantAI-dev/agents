import type {
  AdminImageCatalogEntryDto,
  AdminImageCatalogResponse,
  AdminUpdateImageModelRequest,
} from "@rantai/api-client";
import { Button, Card, EmptyState, SelectMenu, Switch } from "@rantai/ui";
import { useEffect, useId, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureCopy, useResource } from "../../lib/resource";
import { useSaveStatus } from "../admin/saveStatus";
import { NoAccess, Skeleton } from "../admin/sections/LiveState";
import { SaveError, SaveIndicator } from "../admin/sections/SaveFeedback";
import { costTierLabel } from "./proposalModel";
import "./images.css";

type AdminImageApi = Pick<RantaiApi, "listAdminImageModels" | "updateAdminImageModel">;

/** The toggle's write. A disabled model leaves the picker and the chat model's tool at once. */
export function setImageModelEnabled(api: AdminImageApi, key: string, on: boolean) {
  return api.updateAdminImageModel(key, { isEnabled: on });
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
  onSave: (n: number) => void;
}) {
  const id = useId();
  const [text, setText] = useState(value == null ? "" : String(value));
  useEffect(() => setText(value == null ? "" : String(value)), [value]);
  const commit = () => {
    const digits = text.replace(/\D/g, "");
    if (!digits) {
      // The server keeps a cap once set; an empty box goes back to it rather than pretending.
      setText(value == null ? "" : String(value));
      return;
    }
    const n = Number(digits);
    if (n !== value) onSave(n);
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
  const [res, reload] = useResource(() => api.listAdminImageModels(), api);
  const [catalog, setCatalog] = useState<AdminImageCatalogResponse | null>(null);
  const save = useSaveStatus();
  useEffect(() => {
    if (res.kind === "ready") setCatalog(res.data);
  }, [res]);

  const patch = async (key: string, body: AdminUpdateImageModelRequest) => {
    if (await save.run(() => api.updateAdminImageModel(key, body))) reload();
  };

  const entries = catalog?.data ?? [];
  const enabled = entries.filter((e) => e.enabled && e.isEnabled);
  const defaultKey = enabled.find((e) => e.isDefault)?.key;
  // Caps belong to the workspace; the route takes any catalog key to carry them.
  const capsKey = defaultKey ?? entries[0]?.key;

  return (
    <Card
      headingLevel="h2"
      title="Image models"
      description="Members can generate images in chat only with the models you turn on."
      actions={<SaveIndicator state={save.state} />}
    >
      <SaveError message={save.error} onDismiss={save.dismissError} />
      {!catalog && res.kind === "loading" ? (
        <Skeleton what="image models" />
      ) : !catalog && res.kind === "error" ? (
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
      ) : catalog && entries.length === 0 ? (
        <EmptyState
          icon="image"
          title="No image models in this deployment"
          description="Image generation stays off until a provider is configured."
        />
      ) : catalog ? (
        <>
          {enabled.length === 0 ? (
            <output className="img-note">
              Image generation is off. Turn on a model below to let members create images in chat.
            </output>
          ) : (
            <div className="img-field img-field--wide">
              <span className="img-field__label">Workspace default</span>
              <SelectMenu
                ariaLabel="Workspace default image model"
                value={defaultKey ?? ""}
                display={defaultKey ? undefined : "Choose a default"}
                options={enabled.map((e) => ({ value: e.key, label: e.displayName }))}
                disabled={save.saving}
                onChange={(key) => void patch(key, { isDefault: true })}
              />
            </div>
          )}
          <ul className="img-models" aria-label="Image models">
            {entries.map((e) => (
              <ModelRow
                key={e.key}
                entry={e}
                enabledCount={enabled.length}
                disabled={save.saving}
                onPatch={(body) => void patch(e.key, body)}
              />
            ))}
          </ul>
          <div className="img-caps">
            <CapField
              label="Per-job cap (credits)"
              value={catalog.perJobCreditCap}
              disabled={save.saving || !capsKey}
              onSave={(n) => capsKey && void patch(capsKey, { perJobCreditCap: n })}
            />
            <CapField
              label="Monthly cap (credits)"
              value={catalog.monthlyCreditCap}
              disabled={save.saving || !capsKey}
              onSave={(n) => capsKey && void patch(capsKey, { monthlyCreditCap: n })}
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
  disabled,
  onPatch,
}: {
  entry: AdminImageCatalogEntryDto;
  enabledCount: number;
  disabled: boolean;
  onPatch: (body: AdminUpdateImageModelRequest) => void;
}) {
  const available = e.isEnabled;
  const on = e.enabled && available;
  const slots = Math.max(enabledCount, e.fallbackOrder ?? 0, 1);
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
        onCheckedChange={(next) => onPatch({ isEnabled: next })}
      />
      {on ? (
        <div className="img-model__extra">
          <span>Fallback</span>
          <SelectMenu
            ariaLabel={`Fallback order for ${e.displayName}`}
            variant="inline"
            value={e.fallbackOrder == null ? "none" : String(e.fallbackOrder)}
            options={[
              // The server keeps an order once set, so "None" is offered only before one is.
              ...(e.fallbackOrder == null ? [{ value: "none", label: "None" }] : []),
              ...ORDINALS.slice(0, slots).map((label, i) => ({ value: String(i + 1), label })),
            ]}
            disabled={disabled}
            onChange={(v) => {
              if (v !== "none") onPatch({ fallbackOrder: Number(v) });
            }}
          />
        </div>
      ) : null}
    </li>
  );
}
