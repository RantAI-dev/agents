import { Icon, cx } from "@rantai/ui";
import { incognitoCopy } from "./incognito";

export interface WorkspaceHeaderProps {
  incognito: boolean;
  onToggleIncognito: () => void;
  firstName: string;
  /** Incognito applies to a chat being composed, so only the empty New chat screen offers it. */
  showIncognitoToggle?: boolean;
}

export function WorkspaceHeader({
  incognito,
  onToggleIncognito,
  firstName,
  showIncognitoToggle = true,
}: WorkspaceHeaderProps) {
  const copy = incognitoCopy(incognito, firstName);
  // Nothing else lives in the bar, so pages without the toggle get their 52px back.
  if (!showIncognitoToggle) return null;
  return (
    <header className={cx("topbar", incognito && "topbar--incognito")}>
      <span key={copy.topLabel} className="topbar__label swap-in">
        {copy.topLabel}
      </span>
      <div className="topbar__end">
        <button
          type="button"
          className="incog-btn"
          aria-pressed={incognito}
          title={copy.toggleLabel}
          onClick={onToggleIncognito}
        >
          <Icon name="ghost" size={15} />
          <span>Incognito</span>
        </button>
      </div>
    </header>
  );
}
