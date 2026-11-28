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

/** A labelled row with a local on/off switch (preferences are not persisted yet). */
export function ToggleRow({
  label,
  description,
  defaultOn,
}: {
  label: string;
  description: string;
  defaultOn: boolean;
}) {
  const [on, setOn] = useState(defaultOn);
  const id = useId();
  return (
    <div className="s-row">
      <div className="s-row__txt">
        <b id={id}>{label}</b>
        <span>{description}</span>
      </div>
      <Switch checked={on} onCheckedChange={setOn} aria-labelledby={id} />
    </div>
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
