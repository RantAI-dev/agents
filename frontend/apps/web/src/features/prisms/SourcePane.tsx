import type { PrismKind, RantaiApi } from "@rantai/api-client";
import { Button, SelectMenu } from "@rantai/ui";
import { useState } from "react";
import { PrismConflictError, patchVersion, ridsIn, saveVersion } from "./prismModel";

export interface SourcePaneProps {
  api: RantaiApi;
  prismId: string;
  kind: PrismKind;
  /** The version being viewed; edits start from it. */
  body: string;
  nextVersion: number;
  onSaved: () => void;
  /** Refetches the Prism after a save was refused because it moved on (409). */
  onReload?: () => void;
}

/** Edit the full source and save a new version, or patch one `data-rid` element in place. */
export function SourcePane({
  api,
  prismId,
  kind,
  body,
  nextVersion,
  onSaved,
  onReload,
}: SourcePaneProps) {
  const [source, setSource] = useState(body);
  const rids = kind === "html" ? ridsIn(body) : [];
  const [rid, setRid] = useState(rids[0] ?? "");
  const [replacement, setReplacement] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [conflict, setConflict] = useState(false);
  const changed = source !== body;

  const run = (work: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    setConflict(false);
    work()
      .then(onSaved)
      .catch((err) => {
        if (err instanceof PrismConflictError) {
          setConflict(true);
          setError(
            `Someone saved a newer version while you were editing, so v${nextVersion} wasn't created. Copy your edit, reload, and apply it again.`,
          );
        } else {
          setError("Couldn't save the new version. Try again.");
        }
      })
      .finally(() => setBusy(false));
  };

  return (
    <div className="pz-source">
      <label className="pz-field">
        <span>Source</span>
        <textarea
          className="pz-editor"
          spellCheck={false}
          rows={18}
          value={source}
          onChange={(e) => setSource(e.target.value)}
        />
      </label>
      <div className="pz-form__actions">
        {changed ? (
          <Button variant="ghost" size="sm" onClick={() => setSource(body)}>
            Discard
          </Button>
        ) : null}
        <Button
          variant="primary"
          size="sm"
          disabled={busy || !changed}
          onClick={() =>
            run(() =>
              saveVersion(api, prismId, kind, source, { expectedBaseVersion: nextVersion - 1 }),
            )
          }
        >
          Save v{nextVersion}
        </Button>
      </div>

      {rids.length > 0 ? (
        <fieldset className="pz-patch">
          <legend>Patch an element</legend>
          <div className="pz-field">
            <span>Element</span>
            <SelectMenu
              ariaLabel="Element"
              value={rid}
              options={rids.map((r) => ({ value: r, label: `data-rid="${r}"` }))}
              onChange={setRid}
            />
          </div>
          <label className="pz-field">
            <span>New content</span>
            <input
              value={replacement}
              onChange={(e) => setReplacement(e.target.value)}
              placeholder="Replacement inner HTML"
            />
          </label>
          {changed ? <p className="pz-note">Save or discard your source edits first.</p> : null}
          <div className="pz-form__actions">
            <Button
              size="sm"
              disabled={busy || changed || !rid || !replacement.trim()}
              onClick={() =>
                run(() => patchVersion(api, prismId, body, rid, replacement, nextVersion - 1))
              }
            >
              Apply patch as v{nextVersion}
            </Button>
          </div>
        </fieldset>
      ) : null}

      {error ? (
        <div className="pz-error" role="alert">
          <p>{error}</p>
          {conflict && onReload ? (
            <Button size="sm" onClick={onReload}>
              Reload latest
            </Button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
