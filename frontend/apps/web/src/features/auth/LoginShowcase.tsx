import { Badge, PixelAgentTile, type PixelGlyph } from "@rantai/ui";
import { useEffect, useState } from "react";
import { PixelHorizonWaves, PixelMascot, PixelStarfield } from "../landing/PixelArtwork";

interface PreviewScene {
  id: string;
  tab: string;
  glyph: PixelGlyph;
  prompt: string;
  answer: string;
  cite: string;
  metric: string;
}

const SCENES: readonly [PreviewScene, PreviewScene, PreviewScene] = [
  {
    id: "kb",
    tab: "RantAI-KB · Hybrid Search",
    glyph: "browser",
    prompt: "What retention rules apply to Q4 legal briefs?",
    answer:
      "Briefs stay encrypted in your tenant bucket for 365 days and never enter external model training.",
    cite: "Retention-Policy-v3.pdf · p.6",
    metric: "96% confidence · 0 warnings",
  },
  {
    id: "proj",
    tab: "Projects · Team Context",
    glyph: "workflow",
    prompt: "Draft the rollout checklist for Platform Eng",
    answer:
      "Grounded in 3 linked Knowledge Bases and 12 project files shared with Platform Eng (Editor).",
    cite: "Rollout-Playbook.md · §2.4",
    metric: "FORCE RLS · 4 members",
  },
  {
    id: "agent",
    tab: "Agents · CubeSandbox",
    glyph: "shield",
    prompt: "Verify SOC2 access grants across production KBs",
    answer:
      "Audited 18 collections: all external writes restricted to Editors and Owners with audit logs.",
    cite: "audit_events · 0 violations",
    metric: "KVM sandbox · 142ms",
  },
];

const CYCLE_MS = 6500;

/**
 * Pixelated Lakehouse-style showcase panel beside the sign-in form.
 * Pure fixed sample data (no API calls), calm stepped pixel motion,
 * pauses under `prefers-reduced-motion` or hidden tabs.
 */
export function LoginShowcase({ compact = false }: { compact?: boolean }) {
  const [step, setStep] = useState(0);

  useEffect(() => {
    if (typeof window === "undefined") return;
    if (window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) return;
    const id = window.setInterval(() => {
      if (document.visibilityState === "visible") {
        setStep((n) => (n + 1) % SCENES.length);
      }
    }, CYCLE_MS);
    return () => window.clearInterval(id);
  }, []);

  const scene = SCENES[step] ?? SCENES[0];

  if (compact) {
    return (
      <div className="login-compact" aria-hidden="true">
        <div className="login-compact__head">
          <PixelAgentTile glyph={scene.glyph} size="sm" />
          <span className="rai-mono">{scene.tab}</span>
        </div>
        <p className="login-compact__text">{scene.answer}</p>
        <span className="login-compact__cite rai-mono">{scene.cite}</span>
      </div>
    );
  }

  return (
    <section
      aria-label="A preview of the RantAI Agents workspace (sample data)"
      className="login-showcase"
    >
      <div className="login-showcase__bg" aria-hidden="true">
        <div className="login-showcase__grid" />
        <PixelStarfield compact />
        <div className="login-showcase__glow" />
        <PixelHorizonWaves className="login-showcase__waves" />
      </div>

      <div className="login-showcase__badge" aria-hidden="true">
        <PixelMascot size={54} />
        <div>
          <span className="rai-mono login-showcase__tag">{"RANTAI.AGENTS // WORKSPACE"}</span>
          <span className="login-showcase__sub">
            Grounded AI · 5-Layer RBAC · Cloud &amp; On-Prem
          </span>
        </div>
      </div>

      <div className="login-showcase__card" aria-hidden="true">
        <div className="login-showcase__corner login-showcase__corner--tl" />
        <div className="login-showcase__corner login-showcase__corner--tr" />
        <div className="login-showcase__corner login-showcase__corner--bl" />
        <div className="login-showcase__corner login-showcase__corner--br" />

        <div className="login-showcase__bar">
          <span className="login-showcase__dots">
            <span />
            <span />
            <span />
          </span>
          <span className="rai-mono">{scene.tab}</span>
          <Badge tone="accent" dot>
            Sample
          </Badge>
        </div>

        <div className="login-showcase__body">
          <div className="login-showcase__prompt">
            <span className="login-showcase__role rai-mono">YOU</span>
            <p>{scene.prompt}</p>
          </div>

          <div className="login-showcase__reply">
            <PixelAgentTile glyph={scene.glyph} size="sm" />
            <div className="login-showcase__reply-copy">
              <p>
                {scene.answer} <span className="login-showcase__pill">[1]</span>
              </p>
              <div className="login-showcase__receipt">
                <span className="rai-mono">{scene.cite}</span>
                <span className="login-showcase__metric">{scene.metric}</span>
              </div>
            </div>
          </div>

          <div className="login-showcase__steps">
            {SCENES.map((item, idx) => (
              <span
                key={item.id}
                className={
                  idx === step
                    ? "login-showcase__pip login-showcase__pip--active"
                    : "login-showcase__pip"
                }
              />
            ))}
          </div>
        </div>
      </div>

      <p className="login-showcase__caption">
        Every project, knowledge base, and agent in one governed workspace.
      </p>
    </section>
  );
}
