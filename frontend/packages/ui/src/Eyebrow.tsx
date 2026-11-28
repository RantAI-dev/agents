import type { ReactNode } from "react";
import { cx } from "./cx";

export interface EyebrowProps {
  children: ReactNode;
  /** Trailing count, e.g. the number of items in the section. */
  count?: number;
  className?: string;
}

/** Uppercase section label with the brand-blue corner marker. */
export function Eyebrow({ children, count, className }: EyebrowProps) {
  return (
    <span className={cx("rai-eyebrow", className)}>
      {children}
      {count === undefined ? null : <span className="rai-eyebrow__count">{count}</span>}
    </span>
  );
}
