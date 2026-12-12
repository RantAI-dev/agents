// A new agent starts as one request. The answer is saved as a draft only editors see, and the
// conversation goes on in the same screen that edits it.
import type { RantaiApi } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { type FormEvent, useEffect, useRef, useState } from "react";
import type { BuildEntry } from "./BuildPanel";
import type { EditorSection } from "./DraftPanel";
import { type AgentDraft, STARTER_TEMPLATES, draftFromTemplate, emptyDraft } from "./agentDraft";
import { draftWithAi } from "./aiDraft";
import "./agentWork.css";

/** What the editor opens with, besides the agent itself. */
export interface AgentOpening {
  log?: BuildEntry[];
  section?: EditorSection;
}

export interface AgentStartProps {
  api: RantaiApi;
  onBack: () => void;
  /** Saves the draft and opens it; rejects when it could not be saved. */
  onCreate: (draft: AgentDraft, opening: AgentOpening) => Promise<void>;
}

export function AgentStart({ api, onBack, onCreate }: AgentStartProps) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState<"writing" | "saving" | null>(null);
  const [failed, setFailed] = useState(false);
  const [templates, setTemplates] = useState(false);
  // Leaving while the model writes must not leave an agent behind.
  const here = useRef(true);
  useEffect(() => {
    here.current = true;
    return () => {
      here.current = false;
    };
  }, []);

  const create = async (make: () => Promise<[AgentDraft, AgentOpening]>) => {
    if (busy) return;
    setBusy("writing");
    setFailed(false);
    try {
      const [draft, opening] = await make();
      if (!here.current) return;
      setBusy("saving");
      await onCreate(draft, opening);
    } catch {
      setFailed(true);
      setBusy(null);
    }
  };

  const ask = () => {
    const request = text.trim();
    if (!request) return;
    void create(async () => {
      const { draft, changes, summary } = await draftWithAi(api, emptyDraft(), request);
      const named = draft.name.trim() ? draft : { ...draft, name: titleOf(request) };
      return [named, { log: [{ id: 0, request, result: { changes, summary } }] }];
    });
  };

  return (
    <section className="ag-editor" aria-label="New agent">
      <header className="ag-topbar">
        <Crumb onBack={onBack} />
        <span className="ag-topbar__title">New agent</span>
      </header>
      <div className="ag-start">
        <h1>What should this agent do?</h1>
        <form
          className="ag-start__ask"
          onSubmit={(event: FormEvent) => {
            event.preventDefault();
            ask();
          }}
        >
          <textarea
            rows={3}
            value={text}
            maxLength={10_000}
            readOnly={busy !== null}
            placeholder="Describe a task…"
            aria-label="What the agent should do"
            onChange={(event) => setText(event.target.value)}
            onKeyDown={(event) => {
              if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return;
              event.preventDefault();
              ask();
            }}
          />
          <Button
            type="submit"
            variant="primary"
            iconOnly
            aria-label="Create agent"
            disabled={busy !== null || !text.trim()}
            icon={<Icon name="arrow-up" size={16} />}
          />
        </form>
        {busy ? (
          <output className="ag-start__note">
            {busy === "writing" ? "Writing the first draft…" : "Saving the draft…"}
          </output>
        ) : failed ? (
          <p className="ag-error" role="alert">
            The agent wasn't saved. Try again.
          </p>
        ) : null}
        <div className="ag-start__ways">
          <Button
            variant="ghost"
            size="sm"
            disabled={busy !== null}
            aria-expanded={templates}
            aria-controls="ag-start-templates"
            onClick={() => setTemplates((open) => !open)}
          >
            Use a template
            <Icon name="chevron-down" size={14} />
          </Button>
          <Button
            variant="ghost"
            size="sm"
            disabled={busy !== null}
            onClick={() =>
              void create(async () => [
                { ...emptyDraft(), name: "Untitled agent" },
                { section: "instructions" },
              ])
            }
          >
            Write instructions
          </Button>
        </div>
        <ul className="ag-start__templates" id="ag-start-templates" hidden={!templates}>
          {STARTER_TEMPLATES.map((template) => (
            <li key={template.id}>
              <button
                type="button"
                disabled={busy !== null}
                onClick={() => void create(async () => [draftFromTemplate(template), {}])}
              >
                <b>{template.label}</b>
                <span>{template.hint}</span>
              </button>
            </li>
          ))}
        </ul>
      </div>
    </section>
  );
}

/** The way back to the list, the same on a new and an existing agent. */
export function Crumb({ onBack }: { onBack: () => void }) {
  return (
    <>
      <Button
        variant="ghost"
        size="sm"
        className="ag-crumb"
        aria-label="Back to agents"
        icon={<Icon name="chevron-left" size={15} />}
        onClick={onBack}
      >
        Agents
      </Button>
      <span className="ag-crumb__sep" aria-hidden="true">
        /
      </span>
    </>
  );
}

function titleOf(request: string): string {
  const line = request.split("\n")[0]?.trim() ?? "";
  return line.length > 40 ? `${line.slice(0, 39).trimEnd()}…` : line;
}
