import { Switch } from "@rantai/ui";
import { type ReactNode, useId, useState } from "react";

export function Section({
  title,
  description,
  children,
}: {
  title?: string;
  description?: string;
  children: ReactNode;
}) {
  return (
    <section className="s-sec">
      {title ? (
        <div>
          <h3 className="s-sec__title">{title}</h3>
          {description ? <p className="s-sec__sub">{description}</p> : null}
        </div>
      ) : null}
      {children}
    </section>
  );
}

export function Row({
  label,
  description,
  children,
}: {
  label: ReactNode;
  description?: ReactNode;
  children?: ReactNode;
}) {
  return (
    <div className="s-row">
      <div className="s-row__txt">
        <b>{label}</b>
        {description ? <span>{description}</span> : null}
      </div>
      {children}
    </div>
  );
}

/**
 * A labelled on/off row. Uncontrolled (`defaultOn`) for preferences that are not persisted yet;
 * controlled (`checked` + `onChange`) when the value comes from the API.
 */
export function ToggleRow({
  label,
  description,
  defaultOn = false,
  checked,
  onChange,
  disabled,
}: {
  label: string;
  description: string;
  defaultOn?: boolean;
  checked?: boolean;
  onChange?: (on: boolean) => void;
  disabled?: boolean;
}) {
  const [local, setLocal] = useState(defaultOn);
  const id = useId();
  const on = checked ?? local;
  return (
    <div className="s-row">
      <div className="s-row__txt">
        <b id={id}>{label}</b>
        <span>{description}</span>
      </div>
      <Switch
        checked={on}
        onCheckedChange={(next) => {
          if (checked === undefined) setLocal(next);
          onChange?.(next);
        }}
        aria-labelledby={id}
        disabled={disabled}
      />
    </div>
  );
}

/** One-line status under a live section: loading, unavailable, or saved. */
export function LiveNote({
  children,
  tone = "muted",
}: { children: ReactNode; tone?: "muted" | "danger" }) {
  return (
    <p className={`s-live s-live--${tone}`} role={tone === "danger" ? "alert" : "status"}>
      {children}
    </p>
  );
}

export function Meter({ percent, label }: { percent: number; label: string }) {
  const clamped = Math.max(0, Math.min(100, percent));
  return (
    <div
      className="meter"
      role="meter"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={clamped}
    >
      <div className="meter__fill" style={{ width: `${clamped}%` }} />
    </div>
  );
}
