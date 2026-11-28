import type { ReactNode } from "react";
import { Icon, type IconName } from "./Icon";

export interface EmptyStateProps {
  icon?: IconName;
  title: ReactNode;
  description?: ReactNode;
  action?: ReactNode;
}

export function EmptyState({ icon = "sparkle", title, description, action }: EmptyStateProps) {
  return (
    <output className="rai-empty">
      <span className="rai-empty__icon">
        <Icon name={icon} size={20} />
      </span>
      <p className="rai-empty__title">{title}</p>
      {description !== undefined ? <p className="rai-empty__desc">{description}</p> : null}
      {action}
    </output>
  );
}
