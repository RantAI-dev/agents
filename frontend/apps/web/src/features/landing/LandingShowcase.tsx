import { Badge, Eyebrow, Icon, PixelAgentTile, type PixelGlyph } from "@rantai/ui";
import { useState } from "react";

export type ShowcaseTabId = "projects" | "knowledge" | "prisms" | "agents";

interface ShowcaseTab {
  id: ShowcaseTabId;
  label: string;
  glyph: PixelGlyph;
  headline: string;
  summary: string;
  bullets: readonly string[];
}

const TAB_ORDER: readonly ShowcaseTabId[] = ["projects", "knowledge", "prisms", "agents"];

const TABS: Record<ShowcaseTabId, ShowcaseTab> = {
  projects: {
    id: "projects",
    label: "Projects",
    glyph: "workflow",
    headline: "Shared workspaces with living instructions, context, and memory.",
    summary:
      "Bundle project rules, uploaded files, pasted briefs, and linked Knowledge Bases so every chat starts grounded—with per-user and per-group RBAC.",
    bullets: [
      "Attach files, text notes, and whole RantAI-KB collections",
      "Granular Viewer / Editor / Owner grants across teams and groups",
      "Opt-in project memory scoped separately from account memory",
    ],
  },
  knowledge: {
    id: "knowledge",
    label: "RantAI-KB",
    glyph: "browser",
    headline: "55 formats, Outline v2 inspection, and receipts for every claim.",
    summary:
      "Ingest PDFs, spreadsheets, slides, and docs with version tracking. Inspect sections, filter extracted tables visually, and click any inline citation to read the exact page.",
    bullets: [
      "Inline [1] citations open the exact passage and page number",
      "Structured JSON table filtering with matched & excluded receipts",
      "Collection-level RBAC grants enforced on search, read, and chat tools",
    ],
  },
  prisms: {
    id: "prisms",
    label: "Prisms",
    glyph: "slides",
    headline: "Live artifacts built alongside the conversation.",
    summary:
      "Turn answers into interactive HTML tools, React components, charts, or slide decks—versioned automatically with inline team comments.",
    bullets: [
      "Sandboxed live preview right beside the chat thread",
      "Revision history with one-click restore and shareable links",
      "Export cleanly without copy-pasting code blocks",
    ],
  },
  agents: {
    id: "agents",
    label: "Agents & MCP",
    glyph: "mascot",
    headline: "Specialized digital employees with sandboxed execution.",
    summary:
      "Publish reusable agents wired to approved MCP servers and internal APIs. Code runs inside isolated CubeSandbox microVMs with full audit trails.",
    bullets: [
      "Pixel-badged team agents with pinned instructions and KB scopes",
      "MCP tool registry governed per tenant and per group",
      "Isolated execution sandboxes that never touch host secrets",
    ],
  },
};

interface CitationSample {
  id: 1 | 2;
  doc: string;
  page: number;
  quote: string;
  score: string;
}

const CITATIONS: Record<1 | 2, CitationSample> = {
  1: {
    id: 1,
    doc: "Q4-Security-Architecture-v3.pdf",
    page: 14,
    quote:
      "All tenant queries run under PostgreSQL FORCE ROW LEVEL SECURITY with per-request session claims.",
    score: "96% match",
  },
  2: {
    id: 2,
    doc: "RantAI-KB-Retention-Policy.docx",
    page: 6,
    quote:
      "Ingested documents stay inside your workspace bucket and are never used to train external foundation models.",
    score: "93% match",
  },
};

export function LandingShowcase() {
  const [active, setActive] = useState<ShowcaseTabId>("knowledge");
  const [selectedCitation, setSelectedCitation] = useState<1 | 2>(1);

  const tab = TABS[active];
  const citation = CITATIONS[selectedCitation];

  return (
    <section id="capabilities" className="lp-section" aria-labelledby="capabilities-heading">
      <div className="lp-container">
        <div className="lp-section__head">
          <Eyebrow>Workspace</Eyebrow>
          <h2 id="capabilities-heading" className="lp-h2">
            One pixel-sharp surface for projects, knowledge, prisms, and agents.
          </h2>
          <p className="lp-lead">
            Built for teams that want Claude-grade speed without handing their data, permissions, or
            model keys to a black box.
          </p>
        </div>

        <div className="lp-tabs" role="tablist" aria-label="RantAI Agents capabilities">
          {TAB_ORDER.map((id) => {
            const item = TABS[id];
            const isSelected = item.id === active;
            return (
              <button
                key={item.id}
                type="button"
                role="tab"
                id={`lp-tab-${item.id}`}
                aria-selected={isSelected}
                aria-controls={`lp-panel-${item.id}`}
                className={isSelected ? "lp-tab lp-tab--active" : "lp-tab"}
                onClick={() => setActive(item.id)}
              >
                <PixelAgentTile
                  glyph={item.glyph}
                  size="sm"
                  variant={isSelected ? "agent" : "neutral"}
                />
                <span>{item.label}</span>
              </button>
            );
          })}
        </div>

        <div
          id={`lp-panel-${tab.id}`}
          role="tabpanel"
          aria-labelledby={`lp-tab-${tab.id}`}
          className="lp-showcase-grid"
        >
          <div className="lp-showcase-copy">
            <h3 className="lp-h3">{tab.headline}</h3>
            <p className="lp-body">{tab.summary}</p>
            <ul className="lp-checklist">
              {tab.bullets.map((line) => (
                <li key={line}>
                  <Icon name="check" size={14} className="lp-check-ico" />
                  <span>{line}</span>
                </li>
              ))}
            </ul>
          </div>

          <div className="lp-stage" aria-label={`${tab.label} interactive preview`}>
            <div className="lp-stage__bar">
              <span className="lp-stage__dots" aria-hidden="true">
                <span />
                <span />
                <span />
              </span>
              <span className="lp-stage__path rai-mono">rantai-agents / {tab.id}</span>
              <Badge tone="accent" dot>
                Live preview
              </Badge>
            </div>

            {active === "knowledge" ? (
              <div className="lp-demo-kb">
                <div className="lp-demo-kb__answer">
                  <div className="lp-demo-kb__meta">
                    <PixelAgentTile glyph="browser" size="sm" />
                    <span>Grounded answer · High confidence</span>
                  </div>
                  <p>
                    Every tenant table enforces PostgreSQL{" "}
                    <code className="rai-mono">FORCE RLS</code> per request{" "}
                    <button
                      type="button"
                      className={selectedCitation === 1 ? "lp-cite lp-cite--active" : "lp-cite"}
                      onClick={() => setSelectedCitation(1)}
                    >
                      [1]
                    </button>
                    , and uploaded knowledge documents stay inside your bucket without external
                    training{" "}
                    <button
                      type="button"
                      className={selectedCitation === 2 ? "lp-cite lp-cite--active" : "lp-cite"}
                      onClick={() => setSelectedCitation(2)}
                    >
                      [2]
                    </button>
                    .
                  </p>
                </div>

                <div className="lp-demo-kb__receipt">
                  <div className="lp-demo-kb__receipt-head">
                    <span className="rai-mono">{citation.doc}</span>
                    <Badge tone="success">
                      p.{citation.page} · {citation.score}
                    </Badge>
                  </div>
                  <blockquote>“{citation.quote}”</blockquote>
                  <div className="lp-demo-kb__table-note">
                    <span className="rai-mono">table_query</span>
                    <span>42 matched · 0 excluded · 0 warnings</span>
                  </div>
                </div>
              </div>
            ) : null}

            {active === "projects" ? (
              <div className="lp-demo-proj">
                <div className="lp-demo-proj__head">
                  <div>
                    <strong>Q4 Enterprise Rollout</strong>
                    <span className="rai-muted">Shared with Platform Eng · 3 KB collections</span>
                  </div>
                  <Badge tone="accent">Editor</Badge>
                </div>
                <div className="lp-demo-proj__cards">
                  <div className="lp-mini-card">
                    <span className="lp-mini-card__k">Instructions</span>
                    <p>Answer concisely in Bahasa Indonesia or English. Cite policy section IDs.</p>
                  </div>
                  <div className="lp-mini-card">
                    <span className="lp-mini-card__k">Attached context</span>
                    <ul className="lp-mini-list">
                      <li>Security-FAQ-2026.pdf · 18 pages</li>
                      <li>KB: Legal &amp; Compliance · 412 docs</li>
                      <li>Account memory: enabled</li>
                    </ul>
                  </div>
                </div>
              </div>
            ) : null}

            {active === "prisms" ? (
              <div className="lp-demo-prism">
                <div className="lp-demo-prism__head">
                  <span className="rai-mono">revenue-forecast.prism.tsx</span>
                  <Badge tone="success">v4 · Sandboxed</Badge>
                </div>
                <div className="lp-demo-prism__bars" aria-hidden="true">
                  {[42, 58, 51, 74, 86, 94].map((h, i) => (
                    <div key={h} className="lp-demo-prism__col">
                      <span className="lp-demo-prism__bar" style={{ height: `${h}%` }} />
                      <span className="rai-mono">Q{i + 1}</span>
                    </div>
                  ))}
                </div>
                <div className="lp-demo-prism__foot">
                  <span>Interactive chart · 2 team comments resolved</span>
                  <span className="rai-mono">128ms render</span>
                </div>
              </div>
            ) : null}

            {active === "agents" ? (
              <div className="lp-demo-agents">
                {[
                  {
                    glyph: "shield" as PixelGlyph,
                    name: "Compliance Reviewer",
                    tools: "RantAI-KB · Audit Log",
                    state: "Verified",
                  },
                  {
                    glyph: "workflow" as PixelGlyph,
                    name: "SQL & Table Analyst",
                    tools: "CubeSandbox · Table Query",
                    state: "Active",
                  },
                  {
                    glyph: "globe" as PixelGlyph,
                    name: "Incident Responder",
                    tools: "MCP Pager · Runbooks KB",
                    state: "Active",
                  },
                ].map((agent) => (
                  <div key={agent.name} className="lp-agent-row">
                    <PixelAgentTile glyph={agent.glyph} size="md" />
                    <div className="lp-agent-row__meta">
                      <strong>{agent.name}</strong>
                      <span className="rai-mono">{agent.tools}</span>
                    </div>
                    <Badge tone="success" dot>
                      {agent.state}
                    </Badge>
                  </div>
                ))}
              </div>
            ) : null}
          </div>
        </div>
      </div>
    </section>
  );
}
