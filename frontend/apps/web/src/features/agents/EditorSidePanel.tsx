import type { AgentDto, RantaiApi } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { type Dispatch, type FormEvent, type SetStateAction, useState } from "react";
import { TestPanel } from "./TestPanel";
import type { AgentDraft } from "./agentDraft";
import { type AiDraftResult, draftWithAi, mergeDraft } from "./aiDraft";
import type { DraftChange } from "./buildRequest";

type SideTab = "build" | "test";

interface BuildEntry {
  id: number;
  request: string;
  /** Null while the assistant is still drafting. */
  result: Pick<AiDraftResult, "changes" | "summary" | "source"> | null;
}

export interface EditorSidePanelProps {
  api: RantaiApi;
  agent: AgentDto;
  draft: AgentDraft;
  onDraftChange: Dispatch<SetStateAction<AgentDraft>>;
  hasUnsaved: boolean;
  initialTab?: SideTab;
  /** Test cases the agent already has; Save as test case stops at the limit. */
  evalCaseCount?: number;
  onEvalCaseCreated?: () => void;
  onOpenEvals?: () => void;
}

export function EditorSidePanel({
  api,
  agent,
  draft,
  onDraftChange,
  hasUnsaved,
  initialTab = "build",
  evalCaseCount = 0,
  onEvalCaseCreated,
  onOpenEvals,
}: EditorSidePanelProps) {
  const [tab, setTab] = useState<SideTab>(initialTab);
  return (
    <aside className="ag-side" aria-label="Build and test">
      <div className="ag-side__tabs" role="tablist" aria-label="Side panel">
        {(["build", "test"] as const).map((t) => (
          <button
            key={t}
            type="button"
            role="tab"
            aria-selected={tab === t}
            className="ag-tab"
            onClick={() => setTab(t)}
          >
            {t === "build" ? "Build" : "Test"}
          </button>
        ))}
      </div>
      {tab === "build" ? (
        <BuildPanel api={api} draft={draft} onDraftChange={onDraftChange} />
      ) : (
        <TestPanel
          api={api}
          agent={agent}
          draft={draft}
          hasUnsaved={hasUnsaved}
          evalCaseCount={evalCaseCount}
          {...(onEvalCaseCreated ? { onEvalCaseCreated } : {})}
          {...(onOpenEvals ? { onOpenEvals } : {})}
        />
      )}
    </aside>
  );
}

export function ChangeList({ changes }: { changes: readonly DraftChange[] }) {
  return (
    <ul className="ag-diff" aria-label="What changed">
      {changes.map((c) => (
        <li key={`${c.label}-${c.to}`}>
          <span className="ag-diff__label">{c.label}</span>
          {c.from ? (
            <>
              <span className="ag-diff__from">{c.from}</span>
              <span aria-hidden="true"> → </span>
            </>
          ) : null}
          <span className="ag-diff__to">{c.to}</span>
        </li>
      ))}
    </ul>
  );
}

function BuildPanel({
  api,
  draft,
  onDraftChange,
}: {
  api: RantaiApi;
  draft: AgentDraft;
  onDraftChange: Dispatch<SetStateAction<AgentDraft>>;
}) {
  const [input, setInput] = useState("");
  const [log, setLog] = useState<BuildEntry[]>([]);
  const [busy, setBusy] = useState(false);
  const submit = (e: FormEvent) => {
    e.preventDefault();
    const request = input.trim();
    if (!request || busy) return;
    const id = log.length;
    setLog((l) => [...l, { id, request, result: null }]);
    setInput("");
    setBusy(true);
    void draftWithAi(api, draft, request).then((result) => {
      onDraftChange((now) => mergeDraft(draft, result.draft, now));
      setLog((l) => l.map((entry) => (entry.id === id ? { ...entry, result } : entry)));
      setBusy(false);
    });
  };
  return (
    <div className="ag-side__body">
      <ol className="ag-chat" aria-label="Build changes" aria-live="polite">
        {log.length === 0 ? (
          <li className="ag-msg">
            <span className="ag-msg__tag">
              <Icon name="sparkle" size={13} />
            </span>
            <span>Describe a change, like "make answers short and cite sources".</span>
          </li>
        ) : null}
        {log.map((entry) => (
          <li key={entry.id} className="ag-build">
            <span className="ag-msg ag-msg--user">{entry.request}</span>
            {entry.result === null ? (
              <span className="ag-muted">Drafting…</span>
            ) : (
              <>
                {entry.result.summary ? (
                  <span className="ag-muted">{entry.result.summary}</span>
                ) : null}
                {entry.result.changes.length === 0 ? (
                  <span className="ag-muted">Nothing changed.</span>
                ) : (
                  <ChangeList changes={entry.result.changes} />
                )}
              </>
            )}
          </li>
        ))}
      </ol>
      <form className="ag-ask" onSubmit={submit}>
        <input
          value={input}
          onChange={(e) => setInput(e.target.value)}
          placeholder="Describe a change"
          aria-label="Describe a change"
        />
        <Button
          type="submit"
          variant="primary"
          size="sm"
          iconOnly
          aria-label="Apply change"
          disabled={!input.trim() || busy}
          icon={<Icon name="arrow-up" size={15} />}
        />
      </form>
    </div>
  );
}
