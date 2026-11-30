import { Button, Eyebrow, Icon, PixelAgentTile, useTheme } from "@rantai/ui";
import { BrandMark } from "../workspace/BrandMark";
import { LandingGovernance } from "./LandingGovernance";
import { LandingShowcase } from "./LandingShowcase";
import { PixelHorizonWaves, PixelMascot, PixelStarfield } from "./PixelArtwork";

const REASSURANCE = [
  "Cloud or Self-Hosted",
  "PostgreSQL 18 FORCE RLS",
  "Zero Training on Your Data",
] as const;

export function LandingPage({ onNavigate }: { onNavigate: (to: string) => void }) {
  const { theme, toggleTheme } = useTheme();
  const go = onNavigate;

  return (
    <div className="lp-root">
      <header className="lp-nav">
        <div className="lp-container lp-nav__inner">
          <a href="#hero" className="lp-brand">
            <BrandMark size={26} />
            <span className="lp-brand__name">RantAI Agents</span>
            <span className="lp-brand__tag rai-mono">v2</span>
          </a>

          <nav className="lp-nav__links" aria-label="Landing sections">
            <a href="#capabilities">Capabilities</a>
            <a href="#security">Security</a>
            <a href="#deploy">Deploy</a>
            <a href="#faq">FAQ</a>
          </nav>

          <div className="lp-nav__actions">
            <button
              type="button"
              className="lp-theme-btn"
              onClick={toggleTheme}
              aria-label={theme === "dark" ? "Switch to light mode" : "Switch to dark mode"}
              title={theme === "dark" ? "Switch to light mode" : "Switch to dark mode"}
            >
              <Icon name={theme === "dark" ? "sun" : "moon"} size={16} />
            </button>
            <Button variant="ghost" size="sm" onClick={() => go("/login")}>
              Sign in
            </Button>
            <Button variant="primary" size="sm" onClick={() => go("/login")}>
              Launch workspace
            </Button>
          </div>
        </div>
      </header>

      <main id="main">
        <section id="hero" className="lp-hero" aria-labelledby="hero-heading">
          <div className="lp-hero__sky" aria-hidden="true">
            <div className="lp-hero__grid" />
            <PixelStarfield />
            <div className="lp-hero__glow" />
            <PixelHorizonWaves className="lp-hero__waves" />
          </div>

          <div className="lp-container lp-hero__inner">
            <div className="lp-hero__copy">
              <Eyebrow>Enterprise &amp; Cloud AI Workspace</Eyebrow>
              <h1 id="hero-heading" className="lp-hero__title">
                Agents that know your docs, honor your permissions, and run anywhere.
              </h1>
              <p className="lp-hero__sub">
                Projects, RantAI-KB with verifiable page citations, live Prism artifacts, and
                sandboxed MCP agents—crafted in one pixel-sharp workspace built for speed and
                governance.
              </p>

              <div className="lp-hero__ctas">
                <Button variant="primary" size="lg" onClick={() => go("/login")}>
                  Start with RantAI Agents
                </Button>
                <a href="#deploy" className="rai-btn rai-btn--secondary rai-btn--lg">
                  Self-host in 60s
                </a>
              </div>

              <ul className="lp-reassurance">
                {REASSURANCE.map((item) => (
                  <li key={item}>{item}</li>
                ))}
              </ul>
            </div>

            <div className="lp-hero__art" aria-hidden="true">
              <div className="lp-mascot-frame">
                <div className="lp-mascot-frame__corner lp-mascot-frame__corner--tl" />
                <div className="lp-mascot-frame__corner lp-mascot-frame__corner--tr" />
                <div className="lp-mascot-frame__corner lp-mascot-frame__corner--bl" />
                <div className="lp-mascot-frame__corner lp-mascot-frame__corner--br" />

                <div className="lp-mascot-hud">
                  <span className="lp-mascot-hud__dot" />
                  <span className="rai-mono">{"RANTAI.CORE // READY"}</span>
                </div>

                <PixelMascot size={248} trackPointer className="lp-mascot-svg" />

                <div className="lp-mascot-chips">
                  <span className="lp-chip">
                    <PixelAgentTile glyph="browser" size="sm" />
                    <span>55 KB formats</span>
                  </span>
                  <span className="lp-chip">
                    <PixelAgentTile glyph="shield" size="sm" />
                    <span>5-layer RBAC</span>
                  </span>
                  <span className="lp-chip">
                    <PixelAgentTile glyph="slides" size="sm" />
                    <span>Live Prisms</span>
                  </span>
                </div>
              </div>
            </div>
          </div>

          <a href="#capabilities" className="lp-scroll-cue" aria-label="Scroll to capabilities">
            <span className="rai-mono">SCROLL</span>
            <span className="lp-scroll-cue__bar" aria-hidden="true">
              <span className="lp-scroll-cue__px" />
            </span>
          </a>
        </section>

        <LandingShowcase />
        <LandingGovernance onSignIn={() => go("/login")} />

        <section className="lp-final" aria-labelledby="final-heading">
          <div className="lp-final__sky" aria-hidden="true">
            <PixelStarfield compact />
            <PixelHorizonWaves className="lp-final__waves" />
          </div>
          <div className="lp-container lp-final__inner">
            <Eyebrow>Ready when your team is</Eyebrow>
            <h2 id="final-heading" className="lp-final__title">
              Bring your knowledge. Keep your guardrails.
            </h2>
            <p className="lp-final__sub">
              Sign in with Google, Apple, GitHub, or your company OIDC provider—or spin up the
              self-hosted binary inside your own VPC.
            </p>
            <div className="lp-final__actions">
              <Button variant="primary" size="lg" onClick={() => go("/login")}>
                Open RantAI Agents
              </Button>
            </div>
            <div className="lp-final__mascot" aria-hidden="true">
              <PixelMascot size={184} trackPointer />
            </div>
          </div>
        </section>
      </main>

      <footer className="lp-footer">
        <div className="lp-container lp-footer__inner">
          <div className="lp-footer__brand">
            <BrandMark size={22} />
            <span>© {new Date().getFullYear()} RantAI Agents</span>
          </div>
          <div className="lp-footer__links">
            <a href="#capabilities">Capabilities</a>
            <a href="#security">Security</a>
            <a href="#deploy">Deploy</a>
            <button type="button" className="lp-footer__link-btn" onClick={() => go("/login")}>
              Sign in
            </button>
          </div>
        </div>
      </footer>
    </div>
  );
}
