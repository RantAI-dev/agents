import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { HealthState } from "../../lib/api";
import { Composer } from "./Composer";
import { healthSummary } from "./HealthIndicator";
import { WorkspaceHeader } from "./WorkspaceHeader";
import {
  INCOGNITO_NOTE,
  INITIAL_WORKSPACE,
  type WorkspaceView,
  incognitoCopy,
  offersIncognito,
  workspaceReducer,
} from "./incognito";
import { REST_POSE, field } from "./scene/field";
import { disguise } from "./scene/spy";

const online: HealthState = {
  kind: "online",
  health: {
    status: "ok",
    edition: "onprem",
    version: "0.1.0",
    checkedAt: "2026-11-28T00:00:00.000Z",
    sandbox: { hasKvm: true, hasRunsc: false, selectedDriver: "cube_sandbox_kvm" },
  },
};

function header(incognito: boolean, showIncognitoToggle?: boolean) {
  return renderToStaticMarkup(
    <WorkspaceHeader
      incognito={incognito}
      onToggleIncognito={() => undefined}
      firstName="Shiro"
      {...(showIncognitoToggle === undefined ? {} : { showIncognitoToggle })}
    />,
  );
}

/** Spy pixel mascot's ModePicker glyph: the fedora crown row only it draws. */
const SPY_GLYPH_PATH = "M4 0h3v1H4z";

function composer(incognito: boolean) {
  return renderToStaticMarkup(
    <Composer
      incognito={incognito}
      firstName="Shiro"
      model="auto"
      onModelChange={() => undefined}
    />,
  );
}

describe("incognito toggle", () => {
  test("toggling flips incognito on and off", () => {
    const on = workspaceReducer(INITIAL_WORKSPACE, { type: "toggle-incognito" });
    expect(on.incognito).toBe(true);
    expect(workspaceReducer(on, { type: "toggle-incognito" }).incognito).toBe(false);
  });

  test("turning incognito on returns to the composer", () => {
    const elsewhere = workspaceReducer(INITIAL_WORKSPACE, { type: "navigate", view: "agents" });
    expect(workspaceReducer(elsewhere, { type: "toggle-incognito" })).toEqual({
      incognito: true,
      view: "chat",
    });
  });

  test("new chat and navigation end incognito", () => {
    const on = workspaceReducer(INITIAL_WORKSPACE, { type: "toggle-incognito" });
    expect(workspaceReducer(on, { type: "new-chat" }).incognito).toBe(false);
    expect(workspaceReducer(on, { type: "navigate", view: "prisms" }).incognito).toBe(false);
  });

  test("header button reports its pressed state and the header turns muted", () => {
    expect(header(false)).toContain('aria-pressed="false"');
    expect(header(false)).not.toContain("topbar--incognito");
    const on = header(true);
    expect(on).toContain('aria-pressed="true"');
    expect(on).toContain("topbar--incognito");
    expect(on).toContain("Incognito chat");
  });

  test("header no longer carries the health line", () => {
    for (const on of [false, true]) {
      const html = header(on);
      expect(html).not.toContain("Online");
      expect(html).not.toContain("v0.1.0");
      expect(html).not.toContain("health");
    }
  });

  test("header offers the incognito toggle only when asked to", () => {
    expect(header(false, true)).toContain('class="incog-btn"');
    expect(header(true, true)).toContain('class="incog-btn"');
    expect(header(false)).toContain('class="incog-btn"');
    expect(header(false, false)).not.toContain("incog-btn");
    expect(header(true, false)).not.toContain("incog-btn");
    expect(header(true, false)).toBe("");
  });

  test("only the empty New chat screen offers the toggle", () => {
    expect(offersIncognito("chat", false)).toBe(true);
    expect(offersIncognito("chat", true)).toBe(false);
    const elsewhere: WorkspaceView[] = [
      "agents",
      "prisms",
      "projects",
      "tools",
      "knowledge",
      "search",
    ];
    for (const view of elsewhere) expect(offersIncognito(view, false)).toBe(false);
  });

  test("incognito New chat keeps the mascot band and dresses it as a spy", () => {
    const on = composer(true);
    expect(on).toContain("agent-band--spy");
    expect(on).toContain('data-disguise="spy"');
    expect(on).toContain(SPY_GLYPH_PATH);

    const off = composer(false);
    expect(off).toContain("agent-band");
    expect(off).not.toContain("agent-band--spy");
    expect(off).not.toContain(SPY_GLYPH_PATH);
  });

  test("the disguise puts a hat above the head and shades over the eyes", () => {
    const crown: [number, number] = [61.5, -25];
    const leftEye: [number, number] = [34.5, 52];
    expect(disguise(...crown, 0, 0, -1)).toBeNull();
    expect(disguise(...crown, 1, 0, -1)?.[1]).toBe(9);
    expect(disguise(...leftEye, 1, 1, -1)?.[1]).toBe(10);
    // Undisguised, the same eye point is the mascot's eye (region 3), not a lens.
    const at = (lx: number, ly: number, spy: number) =>
      field(
        0.5 + ((lx - 65) / 100) * 0.24,
        0.28 + ((ly - 50) / 100) * 0.24,
        1,
        6,
        1,
        0,
        0,
        REST_POSE,
        spy,
      )[1];
    expect(at(...leftEye, 0)).toBe(3);
    expect(at(...leftEye, 1)).toBe(10);
    expect(at(...crown, 0)).not.toBe(9);
    expect(at(...crown, 1)).toBe(9);
  });

  test("composer shows the calm note only while incognito", () => {
    const off = composer(false);
    expect(off).not.toContain(INCOGNITO_NOTE.replace("'", "&#x27;"));
    expect(off).toContain("Good to see you, Shiro");
    expect(off).toContain("Start a task");

    const on = composer(true);
    expect(on).toContain("This chat won&#x27;t appear in history or update memory.");
    expect(on).toContain("home--incognito");
    expect(on).toContain("You&#x27;re incognito");
    expect(on).not.toContain("Start a task");
  });

  test("copy matches the requested note exactly", () => {
    expect(incognitoCopy(true, "Shiro").note).toBe(
      "This chat won't appear in history or update memory.",
    );
    expect(incognitoCopy(false, "Shiro").note).toBeNull();
  });

  test("composer defaults the model selector to Auto", () => {
    expect(composer(false)).toContain("Model: Auto");
  });
});

describe("health indicator", () => {
  test("summarizes status, edition, and version", () => {
    expect(healthSummary(online)).toEqual({ tone: "ok", text: "Online · On-Premise · v0.1.0" });
    expect(healthSummary({ kind: "offline" }).tone).toBe("down");
    expect(healthSummary({ kind: "loading" }).tone).toBe("pending");
  });
});
