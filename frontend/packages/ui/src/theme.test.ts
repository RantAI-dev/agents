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
    expect(css).toContain("--rai-font-serif:");
    expect(css).toContain(`--rai-radius-pill: ${tokens.radius.pill};`);
  });
});
