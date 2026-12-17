import type { ButtonHTMLAttributes, ReactNode, Ref } from "react";
import { cx } from "./cx";

export type ButtonVariant = "primary" | "secondary" | "ghost" | "danger";
export type ButtonSize = "sm" | "md" | "lg";

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: ButtonVariant;
  size?: ButtonSize;
  icon?: ReactNode;
  /** Square icon-only button; pass `aria-label`. */
  iconOnly?: boolean;
  /** React 19 passes `ref` as a prop; it reaches the `<button>` with the rest. */
  ref?: Ref<HTMLButtonElement>;
}

export function Button({
  variant = "secondary",
  size = "md",
  icon,
  iconOnly = false,
  className,
  type = "button",
  children,
  ...rest
}: ButtonProps) {
  return (
    <button
      type={type}
      className={cx(
        "rai-btn",
        `rai-btn--${variant}`,
        `rai-btn--${size}`,
        iconOnly && "rai-btn--icon",
        className,
      )}
      {...rest}
    >
      {icon}
      {iconOnly ? null : children}
    </button>
  );
}
