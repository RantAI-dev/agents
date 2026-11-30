import { describe, expect, test } from "bun:test";
import { ThemeProvider } from "@rantai/ui";
import { renderToStaticMarkup } from "react-dom/server";
import { LandingPage } from "./LandingPage";
import { PIXEL_STARS } from "./PixelArtwork";

describe("pixelated RantAI Agents landing page", () => {
  test("renders hero, interactive showcase, governance bento, deploy strip, and FAQ", () => {
    const html = renderToStaticMarkup(
      <ThemeProvider storage={null}>
        <LandingPage onNavigate={() => undefined} />
      </ThemeProvider>,
    );
    expect(html).toContain("Agents that know your docs");
    expect(html).toContain("RANTAI.CORE // READY");
    expect(html).toContain("Q4-Security-Architecture-v3.pdf");
    expect(html).toContain("FORCE RLS");
    expect(html).toContain("Instant Cloud Workspace");
    expect(html).toContain("Bring your knowledge. Keep your guardrails.");
  });

  test("pixel starfield is deterministic and bounded inside the sky", () => {
    expect(PIXEL_STARS.length).toBe(44);
    for (const s of PIXEL_STARS) {
      expect(s.left).toBeGreaterThanOrEqual(2);
      expect(s.left).toBeLessThanOrEqual(98);
      expect(s.top).toBeGreaterThanOrEqual(2);
      expect(s.top).toBeLessThanOrEqual(56);
    }
  });
});
