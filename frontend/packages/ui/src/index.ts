import tokens from "../tokens.json" with { type: "json" };

export { tokens };
export type ThemeMode = keyof typeof tokens.color;
