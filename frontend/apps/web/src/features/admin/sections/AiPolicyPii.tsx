import type { CustomRecognizer, PiiAction } from "@rantai/api-client";
import { Button, Card, Icon, SelectMenu } from "@rantai/ui";
import { useEffect, useState } from "react";
import {
  ACTION_OPTIONS,
  BUILTIN_LABEL,
  type Direction,
  linesOf,
  removeCustom,
  setBuiltinAction,
  toPresidio,
  upsertCustom,
} from "../aiPolicy";
import { PresidioImportModal, RecognizerModal } from "./AiPolicyModals";
import type { PolicyEditor } from "./AiPolicySection";

const ACTION_LABEL: Record<PiiAction, string> = { allow: "Allow", mask: "Mask", block: "Block" };

function ActionPick({
  label,
  value,
  disabled,
  onChange,
}: {
  label: string;
  value: PiiAction;
  disabled: boolean;
  onChange: (value: PiiAction) => void;
}) {
  return (
    <SelectMenu<PiiAction>
      ariaLabel={label}
      variant="inline"
      disabled={disabled}
      value={value}
      options={ACTION_OPTIONS}
      onChange={onChange}
    />
  );
}

/** Personal data rules (L0): built-in identifiers, admin recognizers and the allow-list. */
export function PiiCard({ editor }: { editor: PolicyEditor }) {
  const { policy, saving, save } = editor;
  const [editing, setEditing] = useState<{ index: number | null } | null>(null);
  const [importing, setImporting] = useState(false);
  const [allowDraft, setAllowDraft] = useState(policy.pii.allowList.join("\n"));
  useEffect(() => setAllowDraft(policy.pii.allowList.join("\n")), [policy.pii.allowList]);
  const allowChanged = linesOf(allowDraft).join("\n") !== policy.pii.allowList.join("\n");

  const setAction =
    (entity: (typeof policy.pii.builtins)[number]["entity"], d: Direction) => (action: PiiAction) =>
      save(setBuiltinAction(policy, entity, d, action));

  const exportPresidio = () => {
    const blob = new Blob([JSON.stringify(toPresidio(policy.pii.custom), null, 2)], {
      type: "application/json",
    });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = "recognizers.json";
    a.click();
    URL.revokeObjectURL(url);
  };

  return (
    <Card
      headingLevel="h2"
      title="Personal data"
      description="Rules that find identifiers in prompts and answers. Mask replaces them with a label; Block stops the message."
    >
      <div className="adm-tbl-wrap">
        <table className="adm-tbl aip-tbl">
          <thead>
            <tr>
              <th scope="col">Identifier</th>
              <th scope="col">In prompts</th>
              <th scope="col">In answers</th>
            </tr>
          </thead>
          <tbody>
            {policy.pii.builtins.map((r) => {
              const meta = BUILTIN_LABEL[r.entity];
              return (
                <tr key={r.entity}>
                  <td className="adm-tbl__lead">
                    <span className="aip-ident">
                      <b>{meta.label}</b>
                      {meta.hint ? <span>{meta.hint}</span> : null}
                    </span>
                  </td>
                  <td>
                    <ActionPick
                      label={`${meta.label} in prompts`}
                      value={r.input}
                      disabled={saving}
                      onChange={setAction(r.entity, "input")}
                    />
                  </td>
                  <td>
                    <ActionPick
                      label={`${meta.label} in answers`}
                      value={r.output}
                      disabled={saving}
                      onChange={setAction(r.entity, "output")}
                    />
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>

      <div className="aip-sub">
        <div className="aip-sub__head">
          <h3 className="aip-sub__title">Your recognizers</h3>
          <div className="aip-sub__actions">
            <Button size="sm" variant="ghost" onClick={() => setImporting(true)}>
              Import from Presidio
            </Button>
            {policy.pii.custom.length > 0 ? (
              <Button size="sm" variant="ghost" onClick={exportPresidio}>
                Export
              </Button>
            ) : null}
            <Button
              size="sm"
              icon={<Icon name="plus" size={14} />}
              onClick={() => setEditing({ index: null })}
            >
              Add recognizer
            </Button>
          </div>
        </div>
        {policy.pii.custom.length === 0 ? (
          <p className="aip-empty">
            Add patterns for identifiers only your organization uses, such as employee numbers or
            project codenames.
          </p>
        ) : (
          <ul className="aip-list">
            {policy.pii.custom.map((r, i) => (
              <RecognizerRow
                key={`${r.entity}-${i}`}
                recognizer={r}
                disabled={saving}
                onEdit={() => setEditing({ index: i })}
                onRemove={() => save(removeCustom(policy, i))}
              />
            ))}
          </ul>
        )}
      </div>

      <div className="aip-sub">
        <label className="field">
          <span className="field__label">Never treat as personal data</span>
          <textarea
            className="field__input rai-mono aip-allow"
            rows={3}
            placeholder={"One exact value per line, e.g. an internal ticket number"}
            value={allowDraft}
            onChange={(e) => setAllowDraft(e.target.value)}
          />
        </label>
        {allowChanged ? (
          <div className="aip-sub__actions">
            <Button
              size="sm"
              variant="ghost"
              onClick={() => setAllowDraft(policy.pii.allowList.join("\n"))}
            >
              Cancel
            </Button>
            <Button
              size="sm"
              disabled={saving}
              onClick={() =>
                save({ ...policy, pii: { ...policy.pii, allowList: linesOf(allowDraft) } })
              }
            >
              Save list
            </Button>
          </div>
        ) : null}
      </div>

      <RecognizerModal
        open={editing !== null}
        initial={editing?.index != null ? policy.pii.custom[editing.index] : undefined}
        taken={policy.pii.custom.filter((_, i) => i !== editing?.index).map((r) => r.entity)}
        onClose={() => setEditing(null)}
        onSave={(r) => {
          save(upsertCustom(policy, editing?.index ?? null, r));
          setEditing(null);
        }}
      />
      <PresidioImportModal
        open={importing}
        onClose={() => setImporting(false)}
        onImport={(list) => {
          save({ ...policy, pii: { ...policy.pii, custom: [...policy.pii.custom, ...list] } });
          setImporting(false);
        }}
      />
    </Card>
  );
}

function RecognizerRow({
  recognizer: r,
  disabled,
  onEdit,
  onRemove,
}: {
  recognizer: CustomRecognizer;
  disabled: boolean;
  onEdit: () => void;
  onRemove: () => void;
}) {
  const detail = [
    r.patterns.length > 0
      ? `${r.patterns.length} pattern${r.patterns.length === 1 ? "" : "s"}`
      : null,
    r.denyList.length > 0 ? `${r.denyList.length} term${r.denyList.length === 1 ? "" : "s"}` : null,
    `prompts: ${ACTION_LABEL[r.input].toLowerCase()}, answers: ${ACTION_LABEL[r.output].toLowerCase()}`,
  ].filter(Boolean);
  return (
    <li className="aip-row">
      <span className="aip-ident">
        <b>
          {r.name} <span className="rai-mono aip-entity">[{r.entity}]</span>
        </b>
        <span>{detail.join(" · ")}</span>
      </span>
      <span className="aip-row__actions">
        <Button size="sm" variant="ghost" disabled={disabled} onClick={onEdit}>
          Edit
        </Button>
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          aria-label={`Remove ${r.name}`}
          disabled={disabled}
          icon={<Icon name="trash" size={14} />}
          onClick={onRemove}
        />
      </span>
    </li>
  );
}
