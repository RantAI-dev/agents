// Curated Prism templates (specimens with rich editorial covers + editable briefs) and category
// covers for personal Prism cards so the gallery feels visual and intent-driven, never IDE-like.

import type { PrismKind } from "@rantai/api-client";

export interface PrismTemplate {
  id: string;
  title: string;
  category: string;
  summary: string;
  brief: string;
  coverKind: PrismKind;
  accent: string;
}

export const HUMAN_KIND_LABELS: Record<PrismKind, string> = {
  react: "Interactive App",
  html: "Interactive App",
  deck: "Slide Deck",
  mermaid: "Diagram",
  svg: "Visual",
  markdown: "Document",
  code: "Script",
  motion: "Motion",
};

/** What "Start from a blank canvas" offers, in order. */
export const BLANK_FORMATS: readonly { kind: PrismKind; label: string }[] = [
  { kind: "react", label: "Interactive App" },
  { kind: "deck", label: "Slide Deck" },
  { kind: "motion", label: "Motion" },
  { kind: "mermaid", label: "Diagram" },
  { kind: "markdown", label: "Document" },
  { kind: "svg", label: "Visual Graphic" },
  { kind: "code", label: "Runnable Script" },
  { kind: "html", label: "Static Web Page" },
];

export const PRISM_TEMPLATES: readonly PrismTemplate[] = [
  {
    id: "weekly-business-review",
    title: "Weekly Business Review",
    category: "Dashboard",
    summary: "Executive KPIs, annotated MRR trend chart, and regional breakdown with live filters.",
    brief:
      "Build an executive Weekly Business Review interactive dashboard with 4 KPI cards (MRR, Net Retention, Active Accounts, Burn Multiple) in tabular numerals, an interactive Recharts area chart comparing actuals vs target with direct labels and timeframe switcher (4W / 12W / YTD), and a sortable regional performance table.",
    coverKind: "react",
    accent: "warm",
  },
  {
    id: "strategy-deck",
    title: "Q3 Strategy Deck",
    category: "Presentation",
    summary:
      "6-slide 16:9 board narrative with title, metric highlights, and two-column trade-offs.",
    brief:
      "Create a crisp 6-slide 16:9 Q3 Strategy Deck covering: (1) Executive headline, (2) Key traction metrics, (3) Market inflection & customer signal, (4) Two-column strategic bets vs non-goals, (5) Execution architecture, and (6) Q3 milestones & owners. Keep every slide to one sharp claim and concise bullets.",
    coverKind: "deck",
    accent: "ink",
  },
  {
    id: "system-architecture",
    title: "System Architecture Map",
    category: "Diagram",
    summary: "Grouped service topology with trust boundaries, async queues, and clear data flows.",
    brief:
      "Draw a clean system architecture Mermaid diagram showing Edge Gateway, Auth/RBAC service, Core API cluster, Async Worker Queue, PostgreSQL with Row-Level Security, and Object Storage grouped into clear trust-boundary subgraphs with concise directional flow labels.",
    coverKind: "mermaid",
    accent: "sage",
  },
  {
    id: "launch-brief",
    title: "Product Launch Brief",
    category: "Document",
    summary:
      "Editorial launch memo with customer problem, success metrics, rollout plan, and risks.",
    brief:
      "Write an editorial Product Launch Brief document with an executive summary, target customer & pain points, measurable launch KPIs table, phased rollout checklist (Internal Beta → Design Partners → GA), and top 3 operational risks with concrete mitigations.",
    coverKind: "markdown",
    accent: "sand",
  },
  {
    id: "launch-film",
    title: "Product Launch Film",
    category: "Motion",
    summary: "A short animated spot: headline reveal, product moment, and a closing line.",
    brief:
      "Make a short product launch film with three shots: a headline reveal, the product with one supporting line, and an end card with the call to action. Show me the storyboard before building it.",
    coverKind: "motion",
    accent: "warm",
  },
];

export const QUICK_INTENTS: readonly { label: string; prompt: string }[] = [
  {
    label: "KPI dashboard",
    prompt:
      "Build an interactive KPI dashboard with metric cards, trend chart, and period filters for ",
  },
  {
    label: "Slide deck",
    prompt: "Create a crisp 6-slide 16:9 presentation deck explaining ",
  },
  {
    label: "Architecture diagram",
    prompt: "Draw a clean grouped architecture diagram showing ",
  },
  {
    label: "Interactive calculator",
    prompt:
      "Build an interactive calculator with sliders, live breakdown chart, and scenario comparison for ",
  },
];

/** Editorial SVG miniature cover representing the deliverable category — zero user code executed. */
export function PrismCardCover({
  kind,
  variant = "neutral",
}: {
  kind: PrismKind;
  variant?: "neutral" | "template";
}) {
  switch (kind) {
    case "react":
    case "html":
      return (
        <div className={`pz-cover pz-cover--app pz-cover--${variant}`} aria-hidden="true">
          <svg viewBox="0 0 280 150" className="pz-cover__svg" role="presentation">
            <rect x="14" y="14" width="252" height="122" rx="10" className="pz-cv-sheet" />
            <rect x="26" y="26" width="66" height="30" rx="6" className="pz-cv-tile" />
            <rect x="100" y="26" width="66" height="30" rx="6" className="pz-cv-tile" />
            <rect x="174" y="26" width="80" height="30" rx="6" className="pz-cv-tile-accent" />
            <rect x="34" y="34" width="28" height="5" rx="2.5" className="pz-cv-line-muted" />
            <rect x="34" y="44" width="42" height="6" rx="3" className="pz-cv-line-strong" />
            <rect x="108" y="34" width="24" height="5" rx="2.5" className="pz-cv-line-muted" />
            <rect x="108" y="44" width="38" height="6" rx="3" className="pz-cv-line-strong" />
            <rect x="182" y="34" width="32" height="5" rx="2.5" className="pz-cv-line-accent" />
            <rect x="182" y="44" width="48" height="6" rx="3" className="pz-cv-line-accent" />
            <path
              d="M28 118 L66 104 L104 108 L142 86 L180 91 L218 72 L252 76 L252 124 L28 124 Z"
              className="pz-cv-area"
            />
            <path
              d="M28 118 L66 104 L104 108 L142 86 L180 91 L218 72 L252 76"
              fill="none"
              strokeWidth="2.4"
              strokeLinecap="round"
              strokeLinejoin="round"
              className="pz-cv-stroke-accent"
            />
            <circle cx="218" cy="72" r="3.5" className="pz-cv-dot" />
          </svg>
        </div>
      );
    case "deck":
      return (
        <div className={`pz-cover pz-cover--deck pz-cover--${variant}`} aria-hidden="true">
          <svg viewBox="0 0 280 150" className="pz-cover__svg" role="presentation">
            <rect x="20" y="18" width="240" height="114" rx="10" className="pz-cv-sheet" />
            <rect x="20" y="18" width="240" height="4" rx="2" className="pz-cv-line-accent" />
            <rect x="38" y="38" width="46" height="5" rx="2.5" className="pz-cv-line-accent" />
            <rect x="38" y="52" width="148" height="11" rx="4" className="pz-cv-line-strong" />
            <rect x="38" y="69" width="110" height="8" rx="3.5" className="pz-cv-line-muted" />
            <rect x="38" y="92" width="62" height="26" rx="6" className="pz-cv-tile" />
            <rect x="109" y="92" width="62" height="26" rx="6" className="pz-cv-tile" />
            <rect x="180" y="92" width="62" height="26" rx="6" className="pz-cv-tile-accent" />
          </svg>
        </div>
      );
    case "mermaid":
      return (
        <div className={`pz-cover pz-cover--diagram pz-cover--${variant}`} aria-hidden="true">
          <svg viewBox="0 0 280 150" className="pz-cover__svg" role="presentation">
            <rect x="14" y="14" width="252" height="122" rx="10" className="pz-cv-sheet" />
            <rect x="28" y="56" width="56" height="36" rx="8" className="pz-cv-tile-accent" />
            <rect x="112" y="30" width="60" height="32" rx="8" className="pz-cv-tile" />
            <rect x="112" y="88" width="60" height="32" rx="8" className="pz-cv-tile" />
            <rect x="198" y="56" width="54" height="36" rx="8" className="pz-cv-tile" />
            <path
              d="M84 74 C98 74 98 46 112 46 M84 74 C98 74 98 104 112 104 M172 46 C186 46 186 74 198 74 M172 104 C186 104 186 74 198 74"
              fill="none"
              strokeWidth="1.8"
              className="pz-cv-stroke-muted"
            />
          </svg>
        </div>
      );
    case "svg":
      return (
        <div className={`pz-cover pz-cover--visual pz-cover--${variant}`} aria-hidden="true">
          <svg viewBox="0 0 280 150" className="pz-cover__svg" role="presentation">
            <rect x="14" y="14" width="252" height="122" rx="10" className="pz-cv-sheet" />
            <circle cx="110" cy="76" r="34" className="pz-cv-tile-accent" />
            <circle cx="164" cy="76" r="28" className="pz-cv-tile" />
            <rect x="132" y="54" width="38" height="44" rx="8" className="pz-cv-stroke-frame" />
          </svg>
        </div>
      );
    case "markdown":
      return (
        <div className={`pz-cover pz-cover--doc pz-cover--${variant}`} aria-hidden="true">
          <svg viewBox="0 0 280 150" className="pz-cover__svg" role="presentation">
            <rect x="34" y="14" width="212" height="122" rx="10" className="pz-cv-sheet" />
            <rect x="54" y="32" width="102" height="9" rx="3.5" className="pz-cv-line-strong" />
            <rect x="54" y="49" width="168" height="5" rx="2.5" className="pz-cv-line-muted" />
            <rect x="54" y="60" width="152" height="5" rx="2.5" className="pz-cv-line-muted" />
            <rect x="54" y="76" width="44" height="5" rx="2.5" className="pz-cv-line-accent" />
            <rect x="54" y="88" width="164" height="5" rx="2.5" className="pz-cv-line-muted" />
            <rect x="54" y="99" width="136" height="5" rx="2.5" className="pz-cv-line-muted" />
            <rect x="54" y="110" width="146" height="5" rx="2.5" className="pz-cv-line-muted" />
          </svg>
        </div>
      );
    case "code":
      return (
        <div className={`pz-cover pz-cover--code pz-cover--${variant}`} aria-hidden="true">
          <svg viewBox="0 0 280 150" className="pz-cover__svg" role="presentation">
            <rect x="14" y="14" width="252" height="122" rx="10" className="pz-cv-sheet" />
            <circle cx="30" cy="28" r="3" className="pz-cv-line-muted" />
            <circle cx="40" cy="28" r="3" className="pz-cv-line-muted" />
            <circle cx="50" cy="28" r="3" className="pz-cv-line-muted" />
            <rect x="28" y="46" width="58" height="6" rx="3" className="pz-cv-line-accent" />
            <rect x="92" y="46" width="76" height="6" rx="3" className="pz-cv-line-strong" />
            <rect x="42" y="62" width="112" height="6" rx="3" className="pz-cv-line-muted" />
            <rect x="42" y="78" width="148" height="6" rx="3" className="pz-cv-line-muted" />
            <rect x="28" y="96" width="90" height="22" rx="6" className="pz-cv-tile-accent" />
          </svg>
        </div>
      );
    case "motion":
      return (
        <div className={`pz-cover pz-cover--motion pz-cover--${variant}`} aria-hidden="true">
          <svg viewBox="0 0 280 150" className="pz-cover__svg" role="presentation">
            <rect x="14" y="14" width="252" height="122" rx="10" className="pz-cv-sheet" />
            <rect x="30" y="28" width="220" height="70" rx="7" className="pz-cv-tile" />
            <rect x="46" y="48" width="84" height="9" rx="3.5" className="pz-cv-line-strong" />
            <rect x="46" y="63" width="58" height="6" rx="3" className="pz-cv-line-muted" />
            <circle cx="206" cy="63" r="19" className="pz-cv-tile-accent" />
            <path d="M200 54 L214 63 L200 72 Z" className="pz-cv-dot" />
            <rect x="30" y="110" width="70" height="12" rx="4" className="pz-cv-tile-accent" />
            <rect x="104" y="110" width="88" height="12" rx="4" className="pz-cv-tile" />
            <rect x="196" y="110" width="54" height="12" rx="4" className="pz-cv-tile" />
            <rect x="128" y="104" width="2.5" height="24" rx="1.25" className="pz-cv-line-strong" />
          </svg>
        </div>
      );
  }
}
