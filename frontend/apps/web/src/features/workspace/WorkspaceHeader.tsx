import { Icon, cx } from "@rantai/ui";
import type { HealthState } from "../../lib/api";
import { HealthIndicator } from "./HealthIndicator";
import { incognitoCopy } from "./incognito";

export interface WorkspaceHeaderProps {
  incognito: boolean;
  onToggleIncognito: () => void;
  health: HealthState;
  firstName: string;
}

export function WorkspaceHeader({
  incognito,
  onToggleIncognito,
  health,
  firstName,
}: WorkspaceHeaderProps) {
  const copy = incognitoCopy(incognito, firstName);
  return (
    <header className={cx("topbar", incognito && "topbar--incognito")}>
      <span className="topbar__label">{copy.topLabel}</span>
      <div className="topbar__end">
        <HealthIndicator state={health} />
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
