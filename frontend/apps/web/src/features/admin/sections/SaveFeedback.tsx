import { Button, Icon } from "@rantai/ui";
import type { SaveState } from "../saveStatus";

/** Card-header slot: "Saving…" then a brief "Saved"; reserves no space when idle. */
export function SaveIndicator({ state }: { state: SaveState }) {
  return (
    <output className="adm-saved" aria-live="polite" data-state={state}>
      {state === "saving" ? (
        "Saving…"
      ) : state === "saved" ? (
        <>
          <Icon name="check" size={13} />
          Saved
        </>
      ) : null}
    </output>
  );
}

/** One error at a time, closable, worded by the server. */
export function SaveError({
  message,
  onDismiss,
}: { message: string | null; onDismiss: () => void }) {
  if (!message) return null;
  return (
    <div className="adm-alert" role="alert">
      <Icon name="alert" size={15} />
      <span>{message}</span>
      <Button
        size="sm"
        variant="ghost"
        iconOnly
        aria-label="Dismiss"
        icon={<Icon name="x" size={14} />}
        onClick={onDismiss}
      />
    </div>
  );
}
