import type { HTMLAttributes, ReactNode } from "react";
import { cx } from "./cx";

export interface CardProps extends Omit<HTMLAttributes<HTMLDivElement>, "title"> {
  title?: ReactNode;
  description?: ReactNode;
  actions?: ReactNode;
  /** Softer panel surface without the hairline border. */
  soft?: boolean;
}

export function Card({
  title,
  description,
  actions,
  soft = false,
  className,
  children,
  ...rest
}: CardProps) {
  const hasHead = title !== undefined || actions !== undefined;
  return (
    <div className={cx("rai-card", soft && "rai-card--soft", className)} {...rest}>
      {hasHead ? (
        <div className="rai-card__head">
          <div className="rai-card__titles">
            {title !== undefined ? <h3 className="rai-card__title">{title}</h3> : null}
            {description !== undefined ? <p className="rai-card__desc">{description}</p> : null}
          </div>
          {actions}
        </div>
      ) : null}
      {children}
    </div>
  );
}
