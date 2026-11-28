import type { HTMLAttributes } from "react";
import { cx } from "./cx";

export type BadgeTone = "neutral" | "accent" | "success" | "warning" | "danger";

export interface BadgeProps extends HTMLAttributes<HTMLSpanElement> {
  tone?: BadgeTone;
  /** Leading status dot; colour carries meaning only for problems or progress. */
  dot?: boolean;
}

export function Badge({ tone = "neutral", dot = false, className, children, ...rest }: BadgeProps) {
  return (
    <span className={cx("rai-badge", `rai-badge--${tone}`, className)} {...rest}>
      {dot ? <span className="rai-badge__dot" aria-hidden="true" /> : null}
      {children}
    </span>
  );
}
