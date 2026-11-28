import type { ButtonHTMLAttributes } from "react";
import { cx } from "./cx";

export interface SwitchProps
  extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, "onChange" | "role" | "aria-checked"> {
  checked: boolean;
  onCheckedChange?: (checked: boolean) => void;
  /** Accessible name when no visible label is associated. */
  label?: string;
}

export function Switch({
  checked,
  onCheckedChange,
  label,
  className,
  disabled,
  ...rest
}: SwitchProps) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      className={cx("rai-switch", className)}
      onClick={() => onCheckedChange?.(!checked)}
      {...rest}
    >
      <span className="rai-switch__thumb" aria-hidden="true" />
    </button>
  );
}
