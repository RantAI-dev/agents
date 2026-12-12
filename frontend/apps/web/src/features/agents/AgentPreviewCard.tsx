import { Badge, type BadgeTone, Icon, PixelAgentTile } from "@rantai/ui";
import type { AgentDraft } from "./agentDraft";
import { agentGlyph } from "./aiDraft";
import "./agentPreview.css";

interface Capability {
  label: string;
  tone: BadgeTone;
}

const cap = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

/** The summary badges a chat user would notice; quiet defaults are left out. */
export function capabilities(draft: AgentDraft, modelLabel: string): Capability[] {
  const out: Capability[] = [
    { label: modelLabel, tone: "accent" },
    { label: `${cap(draft.answerLength)} answers`, tone: "neutral" },
  ];
  if (draft.kbIds.length > 0) {
    out.push({
      label: `${draft.kbIds.length} ${draft.kbIds.length === 1 ? "KB" : "KBs"}`,
      tone: "neutral",
    });
  }
  if (draft.toolIds.length > 0) {
    out.push({
      label: `${draft.toolIds.length} ${draft.toolIds.length === 1 ? "tool" : "tools"}`,
      tone: "neutral",
    });
  }
  if (draft.onlyFromSources) out.push({ label: "Only from sources", tone: "neutral" });
  else if (draft.citeSources) out.push({ label: "Cites sources", tone: "neutral" });
  if (draft.memoryEnabled) out.push({ label: "Memory on", tone: "neutral" });
  if (draft.riskTier === "medium") out.push({ label: "Medium risk", tone: "warning" });
  if (draft.riskTier === "high") out.push({ label: "High risk", tone: "danger" });
  return out;
}

export interface AgentPreviewCardProps {
  draft: AgentDraft;
  modelLabel: string;
  photo?: string | null;
}

/** A live stand-in for the agent's welcome screen, re-rendered on every draft edit. */
export function AgentPreviewCard({ draft, modelLabel, photo }: AgentPreviewCardProps) {
  const name = draft.name.trim() || "Untitled agent";
  const prompt = draft.systemPrompt.trim();
  return (
    <aside className="acr-preview" aria-label="Agent preview">
      <div className="acr-preview__head">
        <span className="acr-live">
          <span className="acr-live__dot" aria-hidden="true" />
          Live preview
        </span>
        <span className="acr-preview__note">What people see when they open it</span>
      </div>

      <div className="acr-stage">
        <div className="acr-stage__hero">
          <PixelAgentTile size="lg" glyph={agentGlyph(draft)} src={photo} />
          <h2 className="acr-stage__name">{name}</h2>
          <p
            className={
              draft.description.trim()
                ? "acr-stage__desc"
                : "acr-stage__desc acr-stage__desc--empty"
            }
          >
            {draft.description.trim() || "A one-line description shows here."}
          </p>
          <ul className="acr-caps" aria-label="Configuration">
            {capabilities(draft, modelLabel).map((c) => (
              <li key={c.label}>
                <Badge tone={c.tone}>{c.label}</Badge>
              </li>
            ))}
          </ul>
        </div>

        {draft.openingQuestions.length > 0 ? (
          <ul className="acr-starters" aria-label="Opening questions">
            {draft.openingQuestions.map((q) => (
              <li key={q} className="acr-starter">
                <span>{q}</span>
                <Icon name="chevron-right" size={14} />
              </li>
            ))}
          </ul>
        ) : (
          <p className="acr-starters__empty">Opening questions appear here as starter prompts.</p>
        )}

        <div className="acr-stage__composer" aria-hidden="true">
          <span>Message {name}</span>
          <span className="acr-stage__send">
            <Icon name="arrow-up" size={14} />
          </span>
        </div>
      </div>

      <details className="acr-instr" open>
        <summary>
          <span className="acr-instr__title">
            <Icon name="doc" size={14} />
            Instructions
          </span>
          <span className="acr-instr__meta">
            {prompt ? `${prompt.split(/\s+/).length} words` : "Empty"}
          </span>
          <Icon name="chevron-down" size={14} />
        </summary>
        <pre className={prompt ? "acr-instr__body" : "acr-instr__body acr-instr__body--empty"}>
          {prompt || "Instructions appear here as you build."}
        </pre>
      </details>
    </aside>
  );
}
