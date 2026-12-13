import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { escapeHandlers } from "./Modal";
import { SettingRow, SettingsList } from "./SettingsList";
import { Tabs, nextTabIndex } from "./Tabs";

describe("SettingsList", () => {
  test("renders flat rows with title, description, note and control", () => {
    const html = renderToStaticMarkup(
      <SettingsList label="Rules">
        <SettingRow
          title="Personal tools"
          description="Members connect their own servers."
          note="No effect while members can't open Tools"
          noteTone="warning"
          control={<button type="button">toggle</button>}
        />
        <SettingRow title="Ask before acting" />
      </SettingsList>,
    );
    expect(html).toContain('<ul class="rai-setlist" aria-label="Rules">');
    expect(html.match(/<li class="rai-setrow"/g)).toHaveLength(2);
    expect(html).toContain('class="rai-setrow__note is-warning"');
    expect(html).toContain('<div class="rai-setrow__control"><button');
    // Rows are siblings in one list: no card or box nested inside a row.
    expect(html).not.toContain("rai-card");
  });

  test("omits note and control slots that were not given", () => {
    const html = renderToStaticMarkup(
      <SettingsList>
        <SettingRow title="Only a title" />
      </SettingsList>,
    );
    expect(html).not.toContain("rai-setrow__note");
    expect(html).not.toContain("rai-setrow__control");
    expect(html).not.toContain("rai-setrow__desc");
  });
});

describe("Tabs", () => {
  const items = [
    { id: "servers", label: "Servers" },
    { id: "policy", label: "Policy" },
    { id: "approvals", label: "Approvals", count: 2 },
  ] as const;

  test("wires tablist, tabs and one labelled tabpanel with a single tab stop", () => {
    const html = renderToStaticMarkup(
      <Tabs label="Tools" items={items} value="policy" onChange={() => undefined}>
        <p>policy body</p>
      </Tabs>,
    );
    expect(html).toContain('role="tablist" aria-label="Tools"');
    expect(html.match(/role="tab"/g)).toHaveLength(3);
    expect(html.match(/aria-selected="true"/g)).toHaveLength(1);
    expect(html.match(/tabindex="0"/g)).toHaveLength(1);
    expect(html.match(/tabindex="-1"/g)).toHaveLength(2);
    const selected = html.match(/id="([^"]+)" aria-selected="true" aria-controls="([^"]+)"/);
    expect(selected).not.toBeNull();
    const [, tabId, panelId] = selected ?? [];
    expect(html).toContain(`role="tabpanel" id="${panelId}" aria-labelledby="${tabId}"`);
    expect(html).toContain("<p>policy body</p>");
    expect(html).toContain('<span class="rai-tabs__count">2</span>');
  });

  test("arrow keys wrap, Home and End jump, other keys are ignored", () => {
    expect(nextTabIndex(0, "ArrowRight", 4)).toBe(1);
    expect(nextTabIndex(3, "ArrowRight", 4)).toBe(0);
    expect(nextTabIndex(0, "ArrowLeft", 4)).toBe(3);
    expect(nextTabIndex(2, "Home", 4)).toBe(0);
    expect(nextTabIndex(1, "End", 4)).toBe(3);
    expect(nextTabIndex(1, "Enter", 4)).toBeNull();
    expect(nextTabIndex(0, "ArrowRight", 0)).toBeNull();
  });
});

describe("Modal", () => {
  test("Escape closes it once, also when the focus is outside; a cancelled file picker does not", () => {
    let closed = 0;
    let prevented = 0;
    const { onKeyDown, onCancel } = escapeHandlers(() => {
      closed += 1;
    });
    const preventDefault = () => {
      prevented += 1;
    };
    onKeyDown({ key: "Enter", preventDefault });
    expect([closed, prevented]).toEqual([0, 0]);
    onKeyDown({ key: "Escape", preventDefault });
    expect([closed, prevented]).toEqual([1, 1]);
    const dialog = new EventTarget() as EventTarget & Element;
    onCancel({ target: dialog, currentTarget: dialog, preventDefault });
    expect([closed, prevented]).toEqual([2, 2]);
    onCancel({ target: new EventTarget(), currentTarget: dialog, preventDefault });
    expect([closed, prevented]).toEqual([2, 3]);
  });
});
