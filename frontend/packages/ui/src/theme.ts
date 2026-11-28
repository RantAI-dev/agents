import tokens from "../tokens.json" with { type: "json" };

export type ThemeMode = keyof typeof tokens.color;
export type ColorToken = keyof (typeof tokens.color)["dark"];

export const THEME_MODES: readonly ThemeMode[] = ["dark", "light"];
export const DEFAULT_THEME: ThemeMode = "dark";
export const THEME_STORAGE_KEY = "rantai.theme";

/** The subset of `Storage` the theme needs, so tests can pass a plain object. */
export interface ThemeStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export function isThemeMode(value: unknown): value is ThemeMode {
  return value === "dark" || value === "light";
}

export function nextTheme(mode: ThemeMode): ThemeMode {
  return mode === "dark" ? "light" : "dark";
}

export function readStoredTheme(storage: ThemeStorage | null | undefined): ThemeMode {
  if (!storage) return DEFAULT_THEME;
  try {
    const value = storage.getItem(THEME_STORAGE_KEY);
    return isThemeMode(value) ? value : DEFAULT_THEME;
  } catch {
    // Private mode or blocked storage: fall back to the default theme.
    return DEFAULT_THEME;
  }
}

export function writeStoredTheme(storage: ThemeStorage | null | undefined, mode: ThemeMode): void {
  if (!storage) return;
  try {
    storage.setItem(THEME_STORAGE_KEY, mode);
  } catch {
    // Persisting is a convenience; the in-memory theme still applies.
  }
}

function kebab(name: string): string {
  return name.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`);
}

/** `--rai-bg-base: #191918;` lines for one theme, straight from `tokens.json`. */
export function themeVariables(mode: ThemeMode): string[] {
  return Object.entries(tokens.color[mode]).map(
    ([name, value]) => `--rai-${kebab(name)}: ${value};`,
  );
}

function sharedVariables(): string[] {
  const fonts = Object.entries(tokens.typography).map(
    ([name, value]) => `--rai-font-${kebab(name)}: ${value};`,
  );
  const radii = Object.entries(tokens.radius).map(
    ([name, value]) => `--rai-radius-${kebab(name)}: ${value};`,
  );
  return [...fonts, ...radii];
}

/**
 * Generates the CSS custom properties for both themes. Dark is also the bare `:root`
 * value so the first paint is dark before the provider sets `data-theme`.
 */
export function buildThemeCss(): string {
  const block = (selector: string, lines: string[]) => `${selector} {\n  ${lines.join("\n  ")}\n}`;
  return [
    block(":root", [...sharedVariables(), ...themeVariables("dark"), "color-scheme: dark;"]),
    block(':root[data-theme="light"]', [...themeVariables("light"), "color-scheme: light;"]),
  ].join("\n");
}

export { tokens };
