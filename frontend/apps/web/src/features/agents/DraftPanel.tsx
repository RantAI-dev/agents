// The draft beside the conversation: what the agent says and does at a glance, one row per
// setting. A row opens its form in the same place.
import type { AgentDto } from "@rantai/api-client";
import { Button, Icon, PixelAgentTile } from "@rantai/ui";
import { type ReactNode, type RefObject, useEffect, useRef } from "react";
import { MODEL_OPTIONS } from "../workspace/data";
import { type AgentDraft, type PublishState, isBuiltInDefaultAgent } from "./agentDraft";
import type { EditorSources } from "./agentsApi";
import { agentGlyph } from "./aiDraft";
import { capitalize } from "./buildRequest";
import { draftUsesDefault } from "./defaultPrompt";

export type EditorSection =
  | "basics"
  | "instructions"
  | "questions"
  | "sources"
  | "tools"
  | "answers"
  | "routing"
  | "tests"
  | "feedback"
  | "share"
  | "history";

export const SECTION_TITLES: Record<EditorSection, string> = {
  basics: "Name and photo",
  instructions: "Instructions",
  questions: "Opening questions",
  sources: "Sources",
  tools: "Tools and pipelines",
  answers: "Answer settings",
  routing: "Auto routing",
  tests: "Saved tests",
  feedback: "Feedback",
  share: "Share",
  history: "History",
};

const plural = (n: number, what: string) => `${n} ${what}${n === 1 ? "" : "s"}`;
const named = (names: readonly string[]) =>
  names.length === 0 ? "None" : names.length === 1 ? names[0] : `${names.length}`;

/** The MCP servers attached to the agent; `hidden` ones are out of this person's sight. */
export interface AttachedServers {
  servers: readonly { id: string; name: string }[];
  hidden: number;
  /** The list didn't load, so nothing here may read as "none attached". */
  failed?: boolean;
}

/** The value each row shows without being opened. */
export function rowValue(
  section: EditorSection,
  draft: AgentDraft,
  sources: EditorSources,
  attached?: AttachedServers,
) {
  switch (section) {
    case "questions":
      return draft.openingQuestions.filter((q) => q.trim()).length || "None";
    case "sources":
      return named(
        draft.kbIds.map((id) => sources.kbs.find((kb) => kb.id === id)?.name ?? "1 source"),
      );
    case "tools": {
      const single = sources.servers
        .filter((s) => s.tools.some((tool) => draft.toolIds.includes(tool.id)))
        .map((s) => ({ id: s.id, name: s.name }));
      const known = [...(attached?.servers ?? []), ...single];
      // By id: two servers may carry the same name.
      const names = [...new Map(known.map((s) => [s.id, s.name])).values()];
      const servers = names.length + (attached?.hidden ?? 0);
      const pipelines = draft.pipelineIds.length;
      const parts = [
        servers === 1 && names[0] ? names[0] : servers > 0 ? plural(servers, "server") : null,
        // Tools of a server this person can't see still count.
        servers === 0 && draft.toolIds.length > 0 ? plural(draft.toolIds.length, "tool") : null,
        pipelines > 0 ? plural(pipelines, "pipeline") : null,
      ].filter(Boolean);
      if (parts.length > 0) return parts.join(", ");
      return attached === undefined ? "…" : attached.failed ? "Didn't load" : "None";
    }
    case "answers": {
      const model = MODEL_OPTIONS.find((m) => m.id === draft.modelId)?.label;
      return [model, capitalize(draft.answerLength)].filter(Boolean).join(", ");
    }
    case "routing":
      return draft.routable ? "Allowed" : "Off";
    default:
      return null;
  }
}

/** The text in sentences, marking those that are not in `saved`. */
export function newSentences(text: string, saved: string): { text: string; isNew: boolean }[] {
  const split = (s: string) => s.match(/[^.!?\n]+[.!?]*\s*|[.!?\n]+\s*/g) ?? [];
  const known = new Set(split(saved).map((s) => s.trim()));
  return split(text).map((s) => ({ text: s, isNew: s.trim() !== "" && !known.has(s.trim()) }));
}

const ROWS = ["questions", "sources", "tools", "answers", "routing"] as const;

export interface DraftOverviewProps {
  agent: AgentDto;
  draft: AgentDraft;
  sources: EditorSources;
  status: PublishState;
  dirty: boolean;
  attached?: AttachedServers | undefined;
  onOpen: (section: EditorSection) => void;
  instructionsRef?: RefObject<HTMLHeadingElement | null>;
}

export function DraftOverview({
  agent,
  draft,
  sources,
  status,
  dirty,
  attached,
  onOpen,
  instructionsRef,
}: DraftOverviewProps) {
  const prompt = draft.systemPrompt.trim();
  const onDefault = draftUsesDefault(
    {
      builtIn: isBuiltInDefaultAgent(agent),
      savedUsesDefault: agent.usesDefaultPrompt ?? false,
      savedPrompt: agent.systemPrompt,
    },
    draft.systemPrompt,
  );
  const state = dirty
    ? "Unsaved changes"
    : status.kind === "draft"
      ? "Saved"
      : status.pendingEdits
        ? "Unpublished changes"
        : "Same as live";
  return (
    <div className="ag-draft">
      <p className="ag-draft__state">
        <span>Draft</span>
        <span className={dirty ? "is-dirty" : undefined}>{state}</span>
      </p>
      <div className="ag-draft__who">
        <PixelAgentTile glyph={agentGlyph(agent)} src={agent.avatarUrl} size="sm" />
        <h2 tabIndex={-1}>{draft.name.trim() || "Untitled agent"}</h2>
        <Button
          variant="ghost"
          size="sm"
          data-opens="basics"
          aria-label="Edit name and photo"
          onClick={() => onOpen("basics")}
        >
          Edit
        </Button>
      </div>
      <p className={draft.description.trim() ? "ag-draft__desc" : "ag-draft__desc ag-muted"}>
        {draft.description.trim() || "No description yet."}
      </p>
      <div className="ag-draft__head">
        <h3 ref={instructionsRef} tabIndex={-1}>
          Instructions
        </h3>
        <Button
          variant="ghost"
          size="sm"
          data-opens="instructions"
          aria-label="Edit instructions"
          onClick={() => onOpen("instructions")}
        >
          Edit
        </Button>
      </div>
      <div className="ag-draft__prompt">
        {onDefault
          ? "Uses RantAI's default instructions."
          : prompt
            ? newSentences(prompt, agent.systemPrompt).map((s, i) =>
                s.isNew ? (
                  // biome-ignore lint/suspicious/noArrayIndexKey: sentences repeat and never move.
                  <mark key={i}>{s.text}</mark>
                ) : (
                  s.text
                ),
              )
            : "No instructions yet."}
      </div>
      <ul className="ag-draft__rows">
        {ROWS.map((id) => (
          <li key={id}>
            <button type="button" data-opens={id} onClick={() => onOpen(id)}>
              <span>{SECTION_TITLES[id]}</span>
              <span className="ag-draft__value">{rowValue(id, draft, sources, attached)}</span>
              <Icon name="chevron-right" size={14} />
            </button>
          </li>
        ))}
      </ul>
    </div>
  );
}

/** One setting in place of the overview, with the way back. */
export function SectionPanel({
  section,
  onClose,
  children,
}: {
  section: EditorSection;
  onClose: () => void;
  children: ReactNode;
}) {
  const heading = useRef<HTMLHeadingElement>(null);
  // biome-ignore lint/correctness/useExhaustiveDependencies: each newly opened section takes focus.
  useEffect(() => heading.current?.focus(), [section]);
  return (
    <div className="ag-sect">
      <header className="ag-sect__head">
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label="Back to the draft"
          icon={<Icon name="chevron-left" size={15} />}
          onClick={onClose}
        />
        <h2 ref={heading} tabIndex={-1}>
          {SECTION_TITLES[section]}
        </h2>
      </header>
      {children}
    </div>
  );
}
