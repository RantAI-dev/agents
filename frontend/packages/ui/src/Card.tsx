import type { HTMLAttributes, ReactNode } from "react";
import { cx } from "./cx";

export interface CardProps extends Omit<HTMLAttributes<HTMLDivElement>, "title"> {
  title?: ReactNode;
  description?: ReactNode;
  actions?: ReactNode;
  /** Semantic heading level for the card title; defaults to `h3`. */
  headingLevel?: "h2" | "h3";
  /** Softer panel surface without the hairline border. */
  soft?: boolean;
}

export function Card({
  title,
  description,
  actions,
  headingLevel = "h3",
  soft = false,
  className,
  children,
  ...rest
}: CardProps) {
  const hasHead = title !== undefined || actions !== undefined;
  const Heading = headingLevel;
  return (
    <div className={cx("rai-card", soft && "rai-card--soft", className)} {...rest}>
      {hasHead ? (
        <div className="rai-card__head">
          <div className="rai-card__titles">
            {title !== undefined ? <Heading className="rai-card__title">{title}</Heading> : null}
            {description !== undefined ? <p className="rai-card__desc">{description}</p> : null}
          </div>
          {actions}
        </div>
      ) : null}
      {children}
    </div>
  );
}
