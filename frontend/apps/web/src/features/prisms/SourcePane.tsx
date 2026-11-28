import type { PrismKind, RantaiApi } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import { useState } from "react";
import { patchVersion, ridsIn, saveVersion } from "./prismModel";

export interface SourcePaneProps {
  api: RantaiApi;
  prismId: string;
  kind: PrismKind;
  /** The version being viewed; edits start from it. */
  body: string;
  nextVersion: number;
  onSaved: () => void;
}

/** Edit the full source and save a new version, or patch one `data-rid` element in place. */
export function SourcePane({ api, prismId, kind, body, nextVersion, onSaved }: SourcePaneProps) {
  const [source, setSource] = useState(body);
  const rids = kind === "html" ? ridsIn(body) : [];
  const [rid, setRid] = useState(rids[0] ?? "");
  const [replacement, setReplacement] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const changed = source !== body;

  const run = (work: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    work()
      .then(onSaved)
      .catch(() => setError("Couldn't save the new version. Try again."))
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
          onClick={() => run(() => saveVersion(api, prismId, kind, source))}
        >
          Save v{nextVersion}
        </Button>
      </div>

      {rids.length > 0 ? (
        <fieldset className="pz-patch">
          <legend>Patch an element</legend>
          <label className="pz-field">
            <span>Element</span>
            <select value={rid} onChange={(e) => setRid(e.target.value)}>
              {rids.map((r) => (
                <option key={r} value={r}>
                  data-rid="{r}"
                </option>
              ))}
            </select>
          </label>
          <label className="pz-field">
            <span>New content</span>
            <input
              value={replacement}
              onChange={(e) => setReplacement(e.target.value)}
              placeholder="Replacement inner HTML"
            />
          </label>
          <div className="pz-form__actions">
            <Button
              size="sm"
              disabled={busy || !rid || !replacement.trim()}
              onClick={() => run(() => patchVersion(api, prismId, body, rid, replacement))}
            >
              Apply patch as v{nextVersion}
            </Button>
          </div>
        </fieldset>
      ) : null}

      {error ? (
        <p className="pz-error" role="alert">
          {error}
        </p>
      ) : null}
    </div>
  );
}
