import { useId } from "react";
import { Icon, type IconName } from "./Icon";
import { cx } from "./cx";

export interface SegmentedOption<T extends string> {
  value: T;
  label: string;
  /** Shows this icon instead of the label, which stays as the accessible name and tooltip. */
  icon?: IconName;
  /** Shown but not pickable, e.g. a state derived from other settings. */
  disabled?: boolean;
}

export interface SegmentedProps<T extends string> {
  label: string;
  options: ReadonlyArray<SegmentedOption<T>>;
  value: T;
  onChange: (value: T) => void;
  className?: string;
}

/** Pill segmented control built on native radio inputs (keyboard arrows work for free). */
export function Segmented<T extends string>({
  label,
  options,
  value,
  onChange,
  className,
}: SegmentedProps<T>) {
  const name = useId();
  return (
    <fieldset className={cx("seg", className)}>
      <legend className="sr-only">{label}</legend>
      {options.map((o) => (
        <label key={o.value} className="seg__btn" title={o.icon ? o.label : undefined}>
          <input
            type="radio"
            className="sr-only"
            name={name}
            value={o.value}
            checked={o.value === value}
            disabled={o.disabled}
            onChange={() => onChange(o.value)}
          />
          {o.icon ? (
            <>
              <Icon name={o.icon} size={15} />
              <span className="sr-only">{o.label}</span>
            </>
          ) : (
            o.label
          )}
        </label>
      ))}
    </fieldset>
  );
}
