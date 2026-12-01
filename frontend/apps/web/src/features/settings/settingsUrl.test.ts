import { describe, expect, test } from "bun:test";
import { parseSettingsParam } from "./settingsUrl";

describe("settings deep-link URL parsing", () => {
  test("parses valid settings tabs and direct memory studio deep link", () => {
    expect(parseSettingsParam("?settings=account")).toEqual({ tab: "account", memoryOpen: false });
    expect(parseSettingsParam("?settings=usage")).toEqual({ tab: "usage", memoryOpen: false });
    expect(parseSettingsParam("?settings=personalization/memory")).toEqual({
      tab: "personalization",
      memoryOpen: true,
    });
    expect(parseSettingsParam("?settings=memory")).toEqual({
      tab: "personalization",
      memoryOpen: true,
    });
  });

  test("ignores missing or unknown settings tabs", () => {
    expect(parseSettingsParam("")).toBeNull();
    expect(parseSettingsParam("?settings=nonexistent")).toBeNull();
  });
});
