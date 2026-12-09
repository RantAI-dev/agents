import { Button, Modal } from "@rantai/ui";
import { type FormEvent, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureOf } from "../../../lib/resource";
import { roleRequestFrom } from "../live";
import { groupPermissions, slugFromName } from "../roles";

/** New role: name, a derived id, and permissions picked from a grouped checklist. */
export function NewRoleModal({
  api,
  open,
  known,
  onClose,
  onCreated,
}: {
  api: RantaiApi;
  open: boolean;
  /** Permissions offered in the checklist. */
  known: readonly string[];
  onClose: () => void;
  onCreated: () => void;
}) {
  const [name, setName] = useState("");
  const [slug, setSlug] = useState<string | null>(null);
  const [picked, setPicked] = useState<ReadonlySet<string>>(new Set());
  const [custom, setCustom] = useState<string[]>([]);
  const [customDraft, setCustomDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const id = slug ?? slugFromName(name);
  const groups = groupPermissions([...new Set([...known, ...custom])]);

  const reset = () => {
    setName("");
    setSlug(null);
    setPicked(new Set());
    setCustom([]);
    setCustomDraft("");
    setError(null);
  };

  const toggle = (perm: string, on: boolean) =>
    setPicked((cur) => {
      const next = new Set(cur);
      if (on) next.add(perm);
      else next.delete(perm);
      return next;
    });

  const addCustom = () => {
    const perm = customDraft.trim();
    if (!perm) return;
    setCustom((cur) => (cur.includes(perm) ? cur : [...cur, perm]));
    toggle(perm, true);
    setCustomDraft("");
  };

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    const parsed = roleRequestFrom(name, id, [...picked].join(" "));
    if (!parsed.ok) {
      setError(parsed.message);
      return;
    }
    setBusy(true);
    try {
      await api.createAdminRole(parsed.body);
      reset();
      onCreated();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal open={open} onClose={onClose} title="New role" size="lg">
      <form className="adm-form" aria-label="New role" onSubmit={(e) => void submit(e)}>
        <div className="adm-form__grid">
          <label className="field">
            <span className="field__label">Name</span>
            <input
              className="field__input"
              placeholder="Contract reviewer"
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </label>
          <label className="field">
            <span className="field__label">Role ID</span>
            <input
              className="field__input rai-mono"
              placeholder="contract-reviewer"
              value={id}
              onChange={(e) => setSlug(e.target.value)}
            />
          </label>
        </div>
        <fieldset className="adm-perm-pick">
          <legend className="field__label">
            Permissions <span className="adm-perm-pick__count">{picked.size} selected</span>
          </legend>
          {groups.map(([group, perms]) => (
            <div key={group} className="adm-perm-group">
              <span className="adm-perm-group__name">{group}</span>
              <div className="adm-perm-group__items">
                {perms.map((p) => (
                  <label key={p} className="adm-check">
                    <input
                      type="checkbox"
                      checked={picked.has(p)}
                      onChange={(e) => toggle(p, e.target.checked)}
                    />
                    <span className="rai-mono">{p}</span>
                  </label>
                ))}
              </div>
            </div>
          ))}
          <div className="adm-perm-custom">
            <input
              className="field__input rai-mono"
              aria-label="Other permission"
              placeholder="Other permission, e.g. reports.export"
              value={customDraft}
              onChange={(e) => setCustomDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  addCustom();
                }
              }}
            />
            <Button size="sm" disabled={!customDraft.trim()} onClick={addCustom}>
              Add
            </Button>
          </div>
        </fieldset>
        {error ? (
          <p className="adm-live adm-live--danger" role="alert">
            {error}
          </p>
        ) : null}
        <div className="adm-form__actions">
          <Button size="sm" variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" size="sm" variant="primary" disabled={busy || !name.trim()}>
            {busy ? "Creating…" : "Create role"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}
