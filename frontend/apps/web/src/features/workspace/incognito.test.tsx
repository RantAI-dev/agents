import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { HealthState } from "../../lib/api";
import { Composer } from "./Composer";
import { healthSummary } from "./HealthIndicator";
import { WorkspaceHeader } from "./WorkspaceHeader";
import { INCOGNITO_NOTE, INITIAL_WORKSPACE, incognitoCopy, workspaceReducer } from "./incognito";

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

function header(incognito: boolean) {
  return renderToStaticMarkup(
    <WorkspaceHeader
      incognito={incognito}
      onToggleIncognito={() => undefined}
      health={online}
      firstName="Shiro"
    />,
  );
}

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
