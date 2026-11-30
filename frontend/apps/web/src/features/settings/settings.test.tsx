import { describe, expect, test } from "bun:test";
import { ThemeProvider, type ThemeStorage } from "@rantai/ui";
import { renderToStaticMarkup } from "react-dom/server";
import type { Edition } from "../../lib/api";
import { json, mockApi } from "../../lib/testing";
import { SAMPLE_USER } from "../workspace/data";
import { SettingsModal } from "./SettingsModal";
import { AppearancePane } from "./panes/AppearancePane";
import {
  SETTINGS_TABS,
  type SettingsTabId,
  filterTabs,
  settingsTabOrDefault,
  tabAfterKey,
} from "./tabs";

function modal(tab: SettingsTabId, edition: Edition | null = "cloud") {
  return renderToStaticMarkup(
    <SettingsModal
      open
      onClose={() => undefined}
      tab={tab}
      onTabChange={() => undefined}
      user={SAMPLE_USER}
      edition={edition}
    />,
  );
}

describe("settings tabs", () => {
  test("has exactly the eight tabs, in order", () => {
    expect(SETTINGS_TABS.map((t) => t.label)).toEqual([
      "Account",
      "Billing",
      "Usage",
      "Appearance",
      "Personalization",
      "Capabilities",
      "Notifications",
      "Privacy",
    ]);
  });

  test("leaves out consumer extras", () => {
    const labels = SETTINGS_TABS.map((t) => t.label.toLowerCase()).join(" ");
    for (const extra of ["wellbeing", "chrome", "voice", "code", "plugins"]) {
      expect(labels).not.toContain(extra);
    }
  });

  test("arrow keys move through tabs and wrap", () => {
    expect(tabAfterKey("account", "ArrowDown")).toBe("billing");
    expect(tabAfterKey("account", "ArrowUp")).toBe("privacy");
    expect(tabAfterKey("privacy", "ArrowDown")).toBe("account");
    expect(tabAfterKey("usage", "Home")).toBe("account");
    expect(tabAfterKey("usage", "End")).toBe("privacy");
    expect(tabAfterKey("usage", "Enter")).toBeNull();
  });

  test("search narrows the rail by tab label and control keywords", () => {
    expect(filterTabs("noti").map((t) => t.id)).toEqual(["notifications"]);
    expect(filterTabs("memory").map((t) => t.id)).toEqual(["personalization"]);
    expect(filterTabs("invoice").map((t) => t.id)).toEqual(["billing"]);
    expect(filterTabs("  ")).toHaveLength(8);
    expect(settingsTabOrDefault("appearance")).toBe("appearance");
    expect(settingsTabOrDefault("voice")).toBe("account");
  });

  test("each tab renders selected with its own pane", () => {
    for (const tab of SETTINGS_TABS) {
      const html = modal(tab.id);
      expect(html).toContain(
        `id="settings-tab-${tab.id}" data-tab="${tab.id}" aria-selected="true"`,
      );
      expect(html.match(/aria-selected="true"/g)).toHaveLength(1);
      expect(html).toContain(`aria-labelledby="settings-tab-${tab.id}"`);
      expect(html).toContain(`>${tab.label}</h2>`);
    }
  });

  test("the rail has no dead API keys link", () => {
    const html = modal("account");
    expect(html).not.toContain("/api-keys");
    expect(html).not.toContain("API keys");
  });

  test("billing avoids fictional records on Cloud and shows honest on-prem copy", () => {
    const cloud = modal("billing", "cloud");
    expect(cloud).toContain("Current plan");
    expect(cloud).toContain("Available plans");
    expect(cloud).not.toContain("Visa •••• 5215");
    expect(cloud).not.toContain("Manage plan");
    const onprem = modal("billing", "onprem");
    expect(onprem).toContain("Bring your own keys");
    expect(onprem).toContain("Admin managed");
    expect(onprem).not.toContain("Manage plan");
    const unknown = modal("billing", null);
    expect(unknown).toContain("Billing details aren&#x27;t available right now");
    expect(unknown).not.toContain("Manage plan");
  });
});

describe("appearance theme switcher", () => {
  const storage: ThemeStorage = { getItem: () => null, setItem: () => undefined };

  test("marks the active theme", () => {
    const render = (initialTheme: "dark" | "light") =>
      renderToStaticMarkup(
        <ThemeProvider storage={storage} initialTheme={initialTheme}>
          <AppearancePane api={mockApi(() => json({})).api} />
        </ThemeProvider>,
      );
    const checkedLabel = (html: string) =>
      html.match(/<label class="theme-card is-on">.*?<span>(Dark|Light)<\/span><\/label>/)?.[1];
    expect(checkedLabel(render("dark"))).toBe("Dark");
    expect(checkedLabel(render("light"))).toBe("Light");
    expect(render("light").match(/checked=""/g)).toHaveLength(2);
  });
});
