import type { AgentDto, RantaiApi } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { type FormEvent, useEffect, useRef, useState } from "react";
import type { AgentDraft } from "./agentDraft";
import { runTestTurn } from "./agentsApi";
import { type DraftChange, applyBuildRequest } from "./buildRequest";

type SideTab = "build" | "test";

interface BuildEntry {
  id: number;
  request: string;
  changes: DraftChange[];
}

interface TestEntry {
  id: number;
  role: "user" | "agent";
  text: string;
  failed?: boolean;
}

export interface EditorSidePanelProps {
  api: RantaiApi;
  agent: AgentDto;
  draft: AgentDraft;
  onDraftChange: (draft: AgentDraft) => void;
  hasUnsaved: boolean;
  initialTab?: SideTab;
}

export function EditorSidePanel({
  api,
  agent,
  draft,
  onDraftChange,
  hasUnsaved,
  initialTab = "build",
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
        <BuildPanel draft={draft} onDraftChange={onDraftChange} />
      ) : (
        <TestPanel api={api} agent={agent} hasUnsaved={hasUnsaved} />
      )}
    </aside>
  );
}

function BuildPanel({
  draft,
  onDraftChange,
}: {
  draft: AgentDraft;
  onDraftChange: (draft: AgentDraft) => void;
}) {
  const [input, setInput] = useState("");
  const [log, setLog] = useState<BuildEntry[]>([]);
  const submit = (e: FormEvent) => {
    e.preventDefault();
    const request = input.trim();
    if (!request) return;
    const { draft: next, changes } = applyBuildRequest(draft, request);
    onDraftChange(next);
    setLog((l) => [...l, { id: l.length, request, changes }]);
    setInput("");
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
            {entry.changes.length === 0 ? (
              <span className="ag-muted">Nothing changed.</span>
            ) : (
              <ul className="ag-diff" aria-label="What changed">
                {entry.changes.map((c) => (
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
          disabled={!input.trim()}
          icon={<Icon name="arrow-up" size={15} />}
        />
      </form>
    </div>
  );
}

function TestPanel({
  api,
  agent,
  hasUnsaved,
}: {
  api: RantaiApi;
  agent: AgentDto;
  hasUnsaved: boolean;
}) {
  const [input, setInput] = useState("");
  const [log, setLog] = useState<TestEntry[]>([]);
  const [busy, setBusy] = useState(false);
  const abort = useRef<AbortController | null>(null);
  useEffect(() => () => abort.current?.abort(), []);

  const submit = (e: FormEvent) => {
    e.preventDefault();
    const text = input.trim();
    if (!text || busy) return;
    const base = log.length;
    const replyId = base + 1;
    setLog((l) => [
      ...l,
      { id: base, role: "user", text },
      { id: replyId, role: "agent", text: "" },
    ]);
    setInput("");
    setBusy(true);
    const controller = new AbortController();
    abort.current = controller;
    const patch = (change: Partial<TestEntry>) =>
      setLog((l) => l.map((m) => (m.id === replyId ? { ...m, ...change } : m)));
    runTestTurn(api, agent, text, (reply) => patch({ text: reply }), controller.signal)
      .then((r) => {
        if (r.failed) patch({ failed: true, text: r.reply || "The test run failed." });
      })
      .catch(() => patch({ failed: true, text: "Couldn't reach the agent. Try again." }))
      .finally(() => setBusy(false));
  };

  return (
    <div className="ag-side__body">
      {hasUnsaved ? (
        <p className="ag-note">Tests run the saved version. Save draft to test your changes.</p>
      ) : null}
      <ol className="ag-chat" aria-label="Test conversation" aria-live="polite">
        {log.length === 0 ? (
          <li className="ag-msg">
            <span>Send a message to try {agent.name}.</span>
          </li>
        ) : null}
        {log.map((m) => (
          <li
            key={m.id}
            className={
              m.role === "user"
                ? "ag-msg ag-msg--user"
                : m.failed
                  ? "ag-msg ag-msg--failed"
                  : "ag-msg"
            }
          >
            <span>{m.text || "…"}</span>
          </li>
        ))}
      </ol>
      <form className="ag-ask" onSubmit={submit}>
        <input
          value={input}
          onChange={(e) => setInput(e.target.value)}
          placeholder={`Message ${agent.name}`}
          aria-label="Test message"
        />
        <Button
          type="submit"
          variant="primary"
          size="sm"
          iconOnly
          aria-label="Send test message"
          disabled={!input.trim() || busy}
          icon={<Icon name="arrow-up" size={15} />}
        />
      </form>
    </div>
  );
}
