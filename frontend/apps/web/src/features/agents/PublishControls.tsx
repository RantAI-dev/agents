import { Badge, Button, Icon } from "@rantai/ui";
import { type FormEvent, useEffect, useRef, useState } from "react";
import type { PublishState } from "./agentDraft";
import "./agentHistory.css";

/** `Published · vN` (plus a pending-edits pill) or `Draft` for an agent never published. */
export function PublishStatus({ state, dirty }: { state: PublishState; dirty: boolean }) {
  if (state.kind === "draft") {
    return (
      <>
        <Badge tone="warning" dot>
          Draft
        </Badge>
        {dirty ? <span className="ag-unsaved">Unsaved changes</span> : null}
      </>
    );
  }
  return (
    <>
      <Badge tone="success" dot>
        {`Published · v${state.version}`}
      </Badge>
      {state.pendingEdits ? (
        <span className="ag-pending" title={`Live users are still on v${state.version}`}>
          Unpublished edits
        </span>
      ) : null}
    </>
  );
}

export interface PublishButtonProps {
  nextVersion: number;
  publishing: boolean;
  disabled: boolean;
  onPublish: (changeSummary: string) => void;
  /** Starts with the note popover open (tests). */
  initialOpen?: boolean;
}

/** `Publish vN` opens a one-field popover for an optional release note; Enter publishes. */
export function PublishButton({
  nextVersion,
  publishing,
  disabled,
  onPublish,
  initialOpen = false,
}: PublishButtonProps) {
  const [open, setOpen] = useState(initialOpen);
  const [note, setNote] = useState("");
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (open) input.current?.focus();
  }, [open]);

  const submit = (e: FormEvent) => {
    e.preventDefault();
    setOpen(false);
    onPublish(note);
    setNote("");
  };

  const label = publishing ? "Publishing…" : `Publish v${nextVersion}`;
  return (
    <div className="ag-publish">
      <Button
        variant="primary"
        size="sm"
        disabled={disabled}
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => setOpen((o) => !o)}
      >
        {label}
      </Button>
      {open ? (
        <form
          className="ag-publish__pop"
          aria-label={`Publish v${nextVersion}`}
          onSubmit={submit}
          onKeyDown={(e) => {
            if (e.key === "Escape") setOpen(false);
          }}
        >
          <label className="ag-field">
            <span>What changed? (optional)</span>
            <input
              ref={input}
              value={note}
              maxLength={240}
              placeholder="e.g. Shorter answers, cites the handbook"
              onChange={(e) => setNote(e.target.value)}
            />
          </label>
          <p className="ag-publish__hint">Live users switch to v{nextVersion} right away.</p>
          <div className="ag-publish__actions">
            <Button size="sm" variant="ghost" onClick={() => setOpen(false)}>
              Cancel
            </Button>
            <Button type="submit" size="sm" variant="primary">
              {`Publish v${nextVersion}`}
            </Button>
          </div>
        </form>
      ) : null}
    </div>
  );
}

/** Shown when a save lost the optimistic-lock race to another editor. */
export function ConflictBanner({
  reloading,
  onReload,
}: {
  reloading: boolean;
  onReload: () => void;
}) {
  return (
    <div className="ag-conflict" role="alert">
      <Icon name="alert" size={15} />
      <span>Someone else saved a newer draft. Reload to avoid overwriting their changes.</span>
      <Button size="sm" disabled={reloading} onClick={onReload}>
        {reloading ? "Reloading…" : "Reload"}
      </Button>
    </div>
  );
}
