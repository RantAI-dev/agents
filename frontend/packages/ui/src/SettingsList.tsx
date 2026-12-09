import type { ReactNode } from "react";
import { cx } from "./cx";

export interface SettingsListProps {
  children: ReactNode;
  /** Accessible name when the list has no visible heading of its own. */
  label?: string;
  className?: string;
}

/** Flat list of settings separated by hairlines; sits directly inside a `Card`, never in a box. */
export function SettingsList({ children, label, className }: SettingsListProps) {
  return (
    <ul className={cx("rai-setlist", className)} aria-label={label}>
      {children}
    </ul>
  );
}

export interface SettingRowProps {
  title: ReactNode;
  description?: ReactNode;
  /** Cross-setting dependency or caveat shown under the description. */
  note?: ReactNode;
  noteTone?: "muted" | "warning";
  /** Leading visual, e.g. an integration glyph. */
  leading?: ReactNode;
  /** The control: a `Switch`, `Segmented`, `Button`… */
  control?: ReactNode;
  className?: string;
}

export function SettingRow({
  title,
  description,
  note,
  noteTone = "muted",
  leading,
  control,
  className,
}: SettingRowProps) {
  return (
    <li className={cx("rai-setrow", className)}>
      {leading ? <span className="rai-setrow__lead">{leading}</span> : null}
      <div className="rai-setrow__text">
        <span className="rai-setrow__title">{title}</span>
        {description !== undefined ? <span className="rai-setrow__desc">{description}</span> : null}
        {note ? (
          <span className={cx("rai-setrow__note", noteTone === "warning" && "is-warning")}>
            {note}
          </span>
        ) : null}
      </div>
      {control ? <div className="rai-setrow__control">{control}</div> : null}
    </li>
  );
}
