import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { HealthState } from "../../lib/api";
import { Composer } from "./Composer";
import { healthSummary } from "./HealthIndicator";
import { ViewStage } from "./ViewStage";
import { WorkspaceHeader } from "./WorkspaceHeader";
import {
  INCOGNITO_NOTE,
  INITIAL_WORKSPACE,
  type WorkspaceView,
  incognitoCopy,
  offersIncognito,
  workspaceReducer,
} from "./incognito";
import { REST_POSE, field, sceneInks, sunsetGlow, toInk } from "./scene/field";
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
    expect(off).not.toContain('class="sugg"');

    const on = composer(true);
    expect(on).toContain("This chat won&#x27;t appear in history or update memory.");
    expect(on).toContain("home--incognito");
    expect(on).toContain("You&#x27;re incognito");
    expect(on).not.toContain('class="sugg"');
  });

  test("copy matches the requested note exactly", () => {
    expect(incognitoCopy(true, "Shiro").note).toBe(
      "This chat won't appear in history or update memory.",
    );
    expect(incognitoCopy(false, "Shiro").note).toBeNull();
  });

  test("a model saved as the removed Auto option shows as the default model", () => {
    expect(composer(false)).toContain("Model: RantAI Nano");
    expect(composer(false)).not.toContain("Model: Auto");
  });
});

const COLS = 200;
const ROWS = 52;

/** Region counts over a 4:1 band, the shape the home page draws. */
function regions(phase: number, spy: number): Map<number, number> {
  const seen = new Map<number, number>();
  for (let j = 0; j < ROWS; j++) {
    for (let i = 0; i < COLS; i++) {
      const [, region] = field(
        (i + 0.5) / COLS,
        (j + 0.5) / ROWS,
        4,
        6,
        phase,
        i,
        j,
        REST_POSE,
        spy,
      );
      seen.set(region, (seen.get(region) ?? 0) + 1);
    }
  }
  return seen;
}

/** Checksum of every pixel's region and ink plus the normal palette, at spy 0. */
function normalDigest(phase: number): string {
  let h = 0;
  const mixIn = (n: number) => {
    h = (Math.imul(h, 31) + n) | 0;
  };
  for (let j = 0; j < ROWS; j++) {
    for (let i = 0; i < COLS; i++) {
      const [light, region] = field(
        (i + 0.5) / COLS,
        (j + 0.5) / ROWS,
        4,
        6,
        phase,
        i,
        j,
        REST_POSE,
        0,
      );
      mixIn(region * 1000 + Math.round(toInk(light, region, phase > 0.5) * 997));
    }
  }
  for (const c of sceneInks(phase, 0).inks.slice(0, 11)) for (const n of c) mixIn(n);
  return (h >>> 0).toString(16);
}

const luminance = ([r, g, b]: readonly number[]) => {
  const lin = (c: number) => {
    const s = c / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * lin(r ?? 0) + 0.7152 * lin(g ?? 0) + 0.0722 * lin(b ?? 0);
};
const contrast = (a: readonly number[], b: readonly number[]) => {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return ((hi ?? 0) + 0.05) / ((lo ?? 0) + 0.05);
};

describe("senja scene", () => {
  // Pinned from the scene before senja existed: incognito must not touch the normal sky.
  test("the normal day and night scenes are unchanged at spy 0", () => {
    expect(normalDigest(0)).toBe("2aa3c425");
    expect(normalDigest(1)).toBe("7829218d");
  });

  test("the sunset glow only appears in incognito, by day and by night", () => {
    for (const phase of [0, 1]) {
      expect(regions(phase, 0).get(11) ?? 0).toBe(0);
      expect(regions(phase, 1).get(11) ?? 0).toBeGreaterThan(200);
    }
    expect(sunsetGlow(0.4, 1, 0)).toBe(0);
    expect(sunsetGlow(0.4, 1, 1)).toBeGreaterThan(0.5);
    // Upper sky stays twilight violet: the glow fades well before the top of the band.
    expect(sunsetGlow(0.05, 1, 1)).toBeLessThan(0.15);
  });

  test("the sun sets low over the skyline in both themes", () => {
    const sunAt = (phase: number, spy: number) =>
      field(0.5, 0.51, 4, 6, phase, 0, 0, REST_POSE, spy)[1];
    for (const phase of [0, 1]) {
      expect(sunAt(phase, 1)).toBe(6);
      expect(sunAt(phase, 0)).not.toBe(6);
    }
  });

  test("senja inks run warm at the horizon and violet above it", () => {
    for (const phase of [0, 1]) {
      const { inks } = sceneInks(phase, 1);
      const [gr, gg, gb] = inks[11] ?? [0, 0, 0];
      expect(gr).toBeGreaterThan(gb + 15);
      expect(gr).toBeGreaterThan(gg);
      const [sr, sg, sb] = inks[0] ?? [0, 0, 0];
      expect(sb).toBeGreaterThan(sg);
      expect(sr).toBeGreaterThan(sg);
    }
  });

  test("the base never moves and text keeps 4.5:1 over every senja ink", () => {
    const text = { day: [10, 12, 14], night: [250, 251, 251] };
    for (const [phase, fg] of [
      [0, text.day],
      [1, text.night],
    ] as const) {
      const { inks, base } = sceneInks(phase, 1);
      expect(base).toEqual(sceneInks(phase, 0).base);
      for (const ink of inks) expect(contrast(ink, fg)).toBeGreaterThanOrEqual(4.5);
    }
  });
});

describe("page motion hooks", () => {
  test("incognito copy swaps carry the fade-rise class", () => {
    const on = composer(true);
    expect(on).toContain('class="incog-banner swap-in"');
    expect(on).toContain('class="home__greeting swap-in"');
    expect(on).toContain('class="composer__note swap-in"');
    expect(header(true)).toContain('class="topbar__label swap-in"');
  });

  test("the view stage wraps the active destination", () => {
    const html = renderToStaticMarkup(
      <ViewStage view="agents">
        <p>page</p>
      </ViewStage>,
    );
    expect(html).toBe('<div class="view-stage" data-view="agents"><p>page</p></div>');
  });
});

describe("health indicator", () => {
  test("summarizes status, edition, and version", () => {
    expect(healthSummary(online)).toEqual({ tone: "ok", text: "Online · On-Premise · v0.1.0" });
    expect(healthSummary({ kind: "offline" }).tone).toBe("down");
    expect(healthSummary({ kind: "loading" }).tone).toBe("pending");
  });
});
