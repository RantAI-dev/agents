import type { EditorSection } from "./DraftPanel";
import type { MoreMenuItem } from "./MoreMenu";

/** What `…` offers. A built-in agent belongs to the workspace and cannot be deleted. */
export function agentActions({
  builtIn,
  deleting,
  onOpen,
  onDelete,
}: {
  builtIn: boolean;
  deleting: boolean;
  onOpen: (section: EditorSection) => void;
  onDelete: () => void;
}): MoreMenuItem[] {
  const actions: MoreMenuItem[] = [
    { label: "Feedback", phoneOnly: true, onSelect: () => onOpen("feedback") },
    { label: "Share", phoneOnly: true, onSelect: () => onOpen("share") },
    { label: "History", onSelect: () => onOpen("history") },
  ];
  const label = deleting ? "Deleting…" : "Delete agent";
  return builtIn
    ? actions
    : [...actions, { label, danger: true, disabled: deleting, onSelect: onDelete }];
}
