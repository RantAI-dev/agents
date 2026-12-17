import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import type { PrismDetailDto } from "@rantai/api-client";
import { useRef, useState } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { errorEnvelope, mockApi } from "../../../lib/testing";
import { PrismCanvas } from "../PrismCanvas";
import { MotionCompare } from "./MotionCompare";
import { MotionSavedCompare } from "./MotionSavedCompare";
import { provideEngine } from "./engine";
import { createHookHarness, findElement } from "./hookHarness";
import { useSavedCompareLeave } from "./savedCompareLeave";
import { compareView, testLineage } from "./testProposals";
import { reviewFilm, testEngine, versionOf } from "./testScenes";

beforeAll(() => provideEngine(testEngine()));
afterAll(() => provideEngine({ status: "loading" }));

function fakeEvent(key: string, target: unknown, nestedPicker = false) {
  const calls = { prevented: 0, stopped: 0 };
  return {
    calls,
    event: {
      key,
      ctrlKey: false,
      altKey: false,
      metaKey: false,
      shiftKey: false,
      defaultPrevented: false,
      target,
      preventDefault: () => {
        calls.prevented += 1;
      },
      stopPropagation: () => {
        calls.stopped += 1;
      },
    },
  };
}

describe("N14 escape leaves comparison without destroying work", () => {
  test("saved compare Escape leaves Diff for Preview and focuses the film", async () => {
    const base = reviewFilm();
    const after = { ...base, scenes: base.scenes.map((s) => ({ ...s })) };
    const records = [
      { ...versionOf(1, base), lineage: null },
      { ...versionOf(2, after), lineage: testLineage(base, after, 1, 2) },
    ];
    let left = 0;
    const compare = createHookHarness(MotionSavedCompare, {
      prismId: "p",
      title: "Sola",
      versions: records,
      selectedVersion: 2,
      onLeave: () => {
        left += 1;
      },
    });
    const section = findElement(compare.tree, (el) => el.type === "section");
    expect(section).not.toBeNull();
    const handler = section?.props.onKeyDown as (e: unknown) => void;
    const plain = fakeEvent("Escape", null);
    handler(plain.event);
    expect(left).toBe(1);
    expect(plain.calls.prevented).toBe(1);
    compare.unmount();

    // Positive control: an open nested picker consumes Escape first; the comparison stays.
    class FakeElement {
      closest() {
        return {};
      }
    }
    const prior = (globalThis as unknown as { Element?: unknown }).Element;
    (globalThis as unknown as { Element?: unknown }).Element = FakeElement;
    try {
      let nestedLeft = 0;
      const nested = createHookHarness(MotionCompare, {
        compare: compareView(),
        title: "Sola",
        prismId: "p",
        version: 2,
        onLeave: () => {
          nestedLeft += 1;
        },
      });
      const node = findElement(nested.tree, (el) => el.type === "section");
      const onKeyDown = node?.props.onKeyDown as (e: unknown) => void;
      const picker = new FakeElement();
      const nestedEvent = fakeEvent("Escape", picker);
      onKeyDown(nestedEvent.event);
      expect(nestedLeft).toBe(0);
      expect(nestedEvent.calls.prevented).toBe(0);
      const handled = fakeEvent("Escape", picker);
      const event = { ...handled.event, defaultPrevented: true };
      onKeyDown(event);
      expect(nestedLeft).toBe(0);
      const leave = fakeEvent("Escape", null);
      onKeyDown(leave.event);
      expect(nestedLeft).toBe(1);
      nested.unmount();
    } finally {
      (globalThis as unknown as { Element?: unknown }).Element = prior;
    }
  });

  test("saved Compare accepts the version-identity gate seam and uses its verified build keys", () => {
    const base = reviewFilm();
    const after = { ...base, scenes: base.scenes.map((s) => ({ ...s })) };
    const records = [
      { ...versionOf(1, base), lineage: null },
      { ...versionOf(2, after), lineage: testLineage(base, after, 1, 2) },
    ];
    const blocked = renderToStaticMarkup(
      <MotionSavedCompare
        prismId="p"
        title="Sola"
        versions={records}
        selectedVersion={2}
        identityOf={(version) =>
          version === 2
            ? { ok: false, notice: <p>Saved build unavailable</p> }
            : { ok: true, buildKey: "a".repeat(64) }
        }
      />,
    );
    expect(blocked).toContain("Saved build unavailable");
    expect(blocked).not.toContain("Before · v1");
    const allowed = renderToStaticMarkup(
      <MotionSavedCompare
        prismId="p"
        title="Sola"
        versions={records}
        selectedVersion={2}
        identityOf={() => ({ ok: true, buildKey: "b".repeat(64) })}
      />,
    );
    expect(allowed).toContain("Before · v1");
    expect(allowed).toContain("After · v2");
  });

  test("PrismCanvas gates the saved comparison through the version identity adapter", () => {
    const base = reviewFilm();
    const after = { ...base, scenes: base.scenes.map((s) => ({ ...s })) };
    const good = [
      { ...versionOf(1, base), lineage: null },
      { ...versionOf(2, after), lineage: testLineage(base, after, 1, 2) },
    ];
    const blockedVersion = {
      ...good[1],
      motionIdentity: {
        ...(good[1]?.motionIdentity ?? {}),
        engineFingerprint: "motion-engine/999",
      },
    };
    const detail: PrismDetailDto = {
      prism: {
        id: "p",
        title: "Sola",
        kind: "motion",
        latestVersion: 2,
        createdAt: "",
      },
      versions: [good[0], blockedVersion] as PrismDetailDto["versions"],
    };
    const { api } = mockApi(() => errorEnvelope(404, "not_found", "x"));
    const html = renderToStaticMarkup(
      <PrismCanvas
        api={api}
        detail={detail}
        selected={2}
        onSelect={() => undefined}
        mode="pane"
        initialTab="diff"
        initialViewport="desktop"
      />,
    );
    expect(html).toContain("different player build");
    expect(html).not.toContain("Before · v1");
  });

  test("PrismCanvas Diff Escape switches to Preview through the saved Compare wiring", async () => {
    const base = reviewFilm();
    const after = { ...base, scenes: base.scenes.map((s) => ({ ...s })) };
    const versions = [
      { ...versionOf(1, base), lineage: null },
      { ...versionOf(2, after), lineage: testLineage(base, after, 1, 2) },
    ];
    const detail: PrismDetailDto = {
      prism: {
        id: "p",
        title: "Sola",
        kind: "motion",
        latestVersion: 2,
        createdAt: "",
      },
      versions,
    };
    const { api } = mockApi(() => errorEnvelope(404, "not_found", "x"));
    const canvas = createHookHarness(PrismCanvas, {
      api,
      detail,
      selected: 2,
      onSelect: () => undefined,
      mode: "pane",
      initialTab: "diff",
      initialViewport: "desktop",
    });
    const section = findElement(canvas.tree, (el) => el.type === "section");
    expect(section).not.toBeNull();
    const handler = findElement(
      canvas.tree,
      (el) => el.type === "section" && typeof el.props.onKeyDown === "function",
    );
    expect(handler).not.toBeNull();
    const event = fakeEvent("Escape", null);
    (handler?.props.onKeyDown as (e: unknown) => void)(event.event);
    await canvas.flush();
    const previewTab = findElement(
      canvas.tree,
      (el) => el.type === "button" && el.props.children === "Preview",
    );
    expect(previewTab?.props["aria-selected"]).toBe(true);
    expect(event.calls.prevented).toBe(1);
    const player = findElement(
      canvas.tree,
      (el) => el.type === "section" && el.props["aria-label"] === "Sola player",
    );
    expect(player).not.toBeNull();
    canvas.unmount();
  });

  test("the leave hook returns to Preview and focuses the film only after it is visible", async () => {
    interface Target {
      focused: number;
      focus: (options?: FocusOptions) => void;
      preventScroll?: boolean;
    }
    const focused: { options?: FocusOptions }[] = [];
    const target = {
      focus: (options?: FocusOptions) => focused.push({ ...(options ? { options } : {}) }),
    };
    function Host({ host }: { host: { querySelector: (selector: string) => unknown } | null }) {
      const ref = useRef<HTMLElement | null>(null);
      // The harness has no DOM; expose a fake host through the same ref the hook reads.
      (ref as { current: unknown }).current = host;
      const [tab, setTab] = useState("diff");
      const [mounted, setMounted] = useState(false);
      const onLeave = useSavedCompareLeave(ref, tab, setTab, () => setMounted(true));
      return (
        <button type="button" data-tab={tab} data-mounted={String(mounted)} onClick={onLeave}>
          leave
        </button>
      );
    }
    const host = {
      querySelector: (selector: string) => (selector === ".mp, .mc" ? target : null),
    };
    const h = createHookHarness(Host, { host });
    const button = findElement(h.tree, (el) => el.type === "button");
    expect(button?.props["data-tab"]).toBe("diff");
    expect(focused).toHaveLength(0);
    (button?.props.onClick as () => void)();
    await h.flush();
    const after = findElement(h.tree, (el) => el.type === "button");
    expect(after?.props["data-tab"]).toBe("preview");
    expect(after?.props["data-mounted"]).toBe("true");
    expect(focused).toEqual([{ options: { preventScroll: true } }]);
    // A negative control: no film in the host still leaves cleanly and never throws.
    const missing = createHookHarness(Host, { host: null });
    const missingButton = findElement(missing.tree, (el) => el.type === "button");
    (missingButton?.props.onClick as () => void)();
    await missing.flush();
    expect(findElement(missing.tree, (el) => el.type === "button")?.props["data-tab"]).toBe(
      "preview",
    );
    h.unmount();
    missing.unmount();
  });
});
