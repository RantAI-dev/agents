import { describe, expect, test } from "bun:test";
import tokens from "../tokens.json" with { type: "json" };
import {
  DEFAULT_THEME,
  THEME_STORAGE_KEY,
  type ThemeStorage,
  buildThemeCss,
  nextTheme,
  readStoredTheme,
  writeStoredTheme,
} from "./theme";

function memoryStorage(
  seed: Record<string, string> = {},
): ThemeStorage & { data: Record<string, string> } {
  const data = { ...seed };
  return {
    data,
    getItem: (key) => data[key] ?? null,
    setItem: (key, value) => {
      data[key] = value;
    },
  };
}

describe("theme switch", () => {
  test("defaults to dark when nothing is stored", () => {
    expect(DEFAULT_THEME).toBe("dark");
    expect(readStoredTheme(memoryStorage())).toBe("dark");
    expect(readStoredTheme(null)).toBe("dark");
  });

  test("toggles between dark and light", () => {
    expect(nextTheme("dark")).toBe("light");
    expect(nextTheme("light")).toBe("dark");
  });

  test("persists the chosen theme and reads it back", () => {
    const storage = memoryStorage();
    writeStoredTheme(storage, "light");
    expect(storage.data[THEME_STORAGE_KEY]).toBe("light");
    expect(readStoredTheme(storage)).toBe("light");
  });

  test("ignores unknown stored values and storage that throws", () => {
    expect(readStoredTheme(memoryStorage({ [THEME_STORAGE_KEY]: "sepia" }))).toBe("dark");
    const broken: ThemeStorage = {
      getItem: () => {
        throw new Error("blocked");
      },
      setItem: () => {
        throw new Error("blocked");
      },
    };
    expect(readStoredTheme(broken)).toBe("dark");
    expect(() => writeStoredTheme(broken, "light")).not.toThrow();
  });

  test("generates CSS variables for both themes from tokens.json", () => {
    const css = buildThemeCss();
    expect(css).toContain(`--rai-bg-base: ${tokens.color.dark.bgBase};`);
    expect(css).toContain(`--rai-accent: ${tokens.color.light.accent};`);
    expect(css).toContain(':root[data-theme="light"]');
    expect(css).toContain("--rai-font-display:");
    expect(css).toContain(`--rai-radius-pill: ${tokens.radius.pill};`);
  });
});

function luminance(hex: string): number {
  const channels = [1, 3, 5].map((i) => Number.parseInt(hex.slice(i, i + 2), 16) / 255);
  const [r = 0, g = 0, b = 0] = channels.map((c) =>
    c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4,
  );
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a: string, b: string): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return ((hi ?? 0) + 0.05) / ((lo ?? 0) + 0.05);
}

describe.each(["dark", "light"] as const)("%s theme contrast (WCAG AA)", (mode) => {
  const c = tokens.color[mode];
  const pairs: [string, string, string, number][] = [
    ["text on base", c.textPrimary, c.bgBase, 12],
    ["secondary text on surface", c.textSecondary, c.bgSurface, 7],
    ["muted text on base", c.textMuted, c.bgBase, 4.5],
    ["muted text on surface", c.textMuted, c.bgSurface, 4.5],
    ["muted text on sidebar", c.textMuted, c.sidebar, 4.5],
    ["text on accent", c.onAccent, c.accent, 4.5],
    ["text on accent hover", c.onAccent, c.accentHover, 4.5],
    ["accent as text on base", c.accent, c.bgBase, 4.5],
    ["success as text on base", c.success, c.bgBase, 4.5],
    ["warning as text on base", c.warning, c.bgBase, 4.5],
    ["danger as text on base", c.danger, c.bgBase, 4.5],
  ];
  test.each(pairs)("%s: %s on %s, at least %d:1", (_name, fg, bg, min) => {
    expect(contrast(fg, bg)).toBeGreaterThanOrEqual(min);
  });
});
