import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { SelectMenu } from "./SelectMenu";
import { moveActive, placeMenu, typeahead } from "./selectMenuLogic";

const viewport = { width: 1000, height: 800 };
const rect = (top: number, left: number, width = 120, height = 28) => ({
  top,
  left,
  width,
  right: left + width,
  bottom: top + height,
});

describe("placeMenu", () => {
  test("opens below the trigger when there is room", () => {
    const p = placeMenu(rect(100, 50), { width: 200, height: 150 }, viewport);
    expect(p).toEqual({ side: "below", top: 134, left: 50, maxHeight: 658 });
  });

  test("flips above when the menu would run off the bottom", () => {
    const p = placeMenu(rect(700, 50), { width: 200, height: 150 }, viewport);
    expect(p.side).toBe("above");
    expect(p.top).toBe(700 - 6 - 150);
  });

  test("clamps a tall menu above a trigger so its top never clips off the viewport", () => {
    const p = placeMenu(rect(340, 500), { width: 280, height: 520 }, { width: 1000, height: 500 });
    expect(p.side).toBe("above");
    expect(p.maxHeight).toBe(326);
    expect(p.top).toBe(8);
    expect(p.top + Math.min(520, p.maxHeight)).toBe(334);
  });

  test("end alignment lines the right edges up and clamps inside the viewport", () => {
    expect(placeMenu(rect(100, 400), { width: 200, height: 100 }, viewport, "end").left).toBe(320);
    expect(placeMenu(rect(100, 940), { width: 200, height: 100 }, viewport).left).toBe(792);
    expect(placeMenu(rect(100, 0), { width: 200, height: 100 }, viewport, "end").left).toBe(8);
  });
});

describe("keyboard", () => {
  test("arrows wrap, Home/End jump, other keys do not move", () => {
    expect(moveActive("ArrowDown", 2, 3)).toBe(0);
    expect(moveActive("ArrowUp", 0, 3)).toBe(2);
    expect(moveActive("ArrowDown", -1, 3)).toBe(0);
    expect(moveActive("End", 0, 3)).toBe(2);
    expect(moveActive("Home", 2, 3)).toBe(0);
    expect(moveActive("x", 1, 3)).toBeNull();
    expect(moveActive("ArrowDown", 0, 0)).toBeNull();
  });

  test("type-ahead finds the next label by first letter and wraps", () => {
    const labels = ["Short", "Balanced", "Scoped", "Thorough"];
    expect(typeahead(labels, "s", 0)).toBe(2);
    expect(typeahead(labels, "S", 2)).toBe(0);
    expect(typeahead(labels, "z", 0)).toBeNull();
    expect(typeahead(labels, "Enter", 0)).toBeNull();
  });
});

describe("SelectMenu render", () => {
  const options = [
    { value: "short", label: "Short answers" },
    { value: "balanced", label: "Balanced answers" },
  ] as const;

  test("renders a themed combobox showing the selected label, closed, and no native select", () => {
    const html = renderToStaticMarkup(
      <SelectMenu
        variant="inline"
        ariaLabel="Answer length"
        value="balanced"
        options={options}
        onChange={() => undefined}
      />,
    );
    expect(html).toContain('role="combobox"');
    expect(html).toContain('aria-label="Answer length"');
    expect(html).toContain('aria-expanded="false"');
    expect(html).toContain(">Balanced answers<");
    expect(html).toContain("rai-select--inline");
    expect(html).not.toContain("<select");
    expect(html).not.toContain('role="listbox"');
  });
});
