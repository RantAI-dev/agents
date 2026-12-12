import { Button, Icon } from "@rantai/ui";
import { type FormEvent, useEffect, useRef, useState } from "react";
import type { PublishState } from "./agentDraft";
import "./agentHistory.css";

/** `Live vN`, or `Not live` for an agent never published. */
export function PublishStatus({ state }: { state: PublishState }) {
  return state.kind === "draft" ? (
    <span className="ag-live ag-live--not">Not live</span>
  ) : (
    <span className="ag-live">Live v{state.version}</span>
  );
}

/** What saving and publishing would do right now. */
export function publishNote(state: PublishState): string {
  if (state.kind === "draft") return "Only people who can edit it see this draft.";
  return state.pendingEdits
    ? `Live v${state.version} stays as it is until you publish.`
    : `Live v${state.version} is up to date.`;
}

export interface PublishButtonProps {
  /** Null until the agent has been live once. */
  nextVersion: number | null;
  publishing: boolean;
  disabled: boolean;
  onPublish: (changeSummary: string, skipEvalGate?: boolean) => void;
  /** True when the agent has eval cases that haven't passed on the current saved draft. */
  evalGateBlocked?: boolean;
  /** True when the current user may override the eval gate (agent owner / admin). */
  canOverrideGate?: boolean;
  onOpenEvals?: () => void;
  /** Starts with the note popover open (tests). */
  initialOpen?: boolean;
}

/** `Publish vN` opens a one-field popover for an optional release note; Enter publishes. */
export function PublishButton({
  nextVersion,
  publishing,
  disabled,
  onPublish,
  evalGateBlocked = false,
  canOverrideGate = false,
  onOpenEvals,
  initialOpen = false,
}: PublishButtonProps) {
  const [open, setOpen] = useState(initialOpen);
  const [note, setNote] = useState("");
  const [overrideGate, setOverrideGate] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (open) {
      setOverrideGate(false);
      input.current?.focus();
    }
  }, [open]);

  const blocked = evalGateBlocked && !overrideGate;

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (blocked) return;
    setOpen(false);
    onPublish(note, overrideGate);
    setNote("");
    setOverrideGate(false);
  };

  const publish = nextVersion === null ? "Publish" : `Publish v${nextVersion}`;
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
        {publishing ? "Publishing…" : publish}
      </Button>
      {open ? (
        <form
          className="ag-publish__pop"
          aria-label={publish}
          onSubmit={submit}
          onKeyDown={(e) => {
            if (e.key === "Escape") setOpen(false);
          }}
        >
          {evalGateBlocked ? (
            <output className="ag-pub-gate">
              <span>Run and pass the saved tests on the latest saved draft before publishing.</span>
              {onOpenEvals ? (
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => {
                    setOpen(false);
                    onOpenEvals();
                  }}
                >
                  Open saved tests
                </Button>
              ) : null}
              {canOverrideGate ? (
                <label className="ag-pub-gate__check">
                  <input
                    type="checkbox"
                    checked={overrideGate}
                    onChange={(e) => setOverrideGate(e.target.checked)}
                  />
                  <span>Publish without passing the tests</span>
                </label>
              ) : null}
            </output>
          ) : null}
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
          <p className="ag-publish__hint">
            {nextVersion === null
              ? "Everyone it is shared with can use it right away."
              : `Live users switch to v${nextVersion} right away.`}
          </p>
          <div className="ag-publish__actions">
            <Button size="sm" variant="ghost" onClick={() => setOpen(false)}>
              Cancel
            </Button>
            <Button type="submit" size="sm" variant="primary" disabled={blocked}>
              {publish}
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
