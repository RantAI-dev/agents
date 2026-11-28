//! Shared design tokens for React Native. Only `tokens.json` is imported from `@rantai/ui`; the
//! package's React DOM components never enter the mobile bundle.

import tokens from "@rantai/ui/tokens.json";

export type ColorScheme = "dark" | "light";
export type ColorTokens = (typeof tokens.color)[ColorScheme];

export const colors: Readonly<Record<ColorScheme, ColorTokens>> = Object.freeze({
  dark: Object.freeze({ ...tokens.color.dark }),
  light: Object.freeze({ ...tokens.color.light }),
});

/** React Native wants unitless numbers; web tokens are CSS `px` strings. */
export function pxToNumber(value: string): number {
  const match = /^(\d+(?:\.\d+)?)px$/.exec(value.trim());
  if (match === null || match[1] === undefined) throw new Error(`not a px token: ${value}`);
  return Number(match[1]);
}

export const radius = Object.freeze({
  sm: pxToNumber(tokens.radius.sm),
  md: pxToNumber(tokens.radius.md),
  lg: pxToNumber(tokens.radius.lg),
  pill: pxToNumber(tokens.radius.pill),
});

/** RN takes one font family name, not a CSS stack; the first entry is the bundled font. */
export function primaryFontFamily(stack: string): string {
  const first = stack.split(",")[0] ?? "";
  return first.trim().replace(/^["']|["']$/g, "");
}

export const fonts = Object.freeze({
  sans: primaryFontFamily(tokens.typography.sans),
  display: primaryFontFamily(tokens.typography.display),
  mono: primaryFontFamily(tokens.typography.mono),
});
