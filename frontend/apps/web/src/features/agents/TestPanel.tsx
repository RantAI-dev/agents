import type {
  AgentDto,
  ChatCitationDto,
  McpApprovalRequest,
  RantaiApi,
  TestHistoryTurn,
} from "@rantai/api-client";
import { Button, Icon, cx } from "@rantai/ui";
import { type FormEvent, type ReactNode, useEffect, useRef, useState } from "react";
import { CitedMarkdown, SourcesCard } from "../knowledge/CitedAnswer";
import { approveToolRequest, denyToolRequest } from "../tools/tools";
import { ApprovalRequestCard } from "../workspace/ApprovalRequestCard";
import { MarkdownBody } from "../workspace/MarkdownBody";
import { ToolTrace } from "../workspace/ToolTrace";
import { type Retraction, retractionNotice } from "../workspace/answerGuard";
import type { ToolCallTrace } from "../workspace/toolCalls";
import { useStickToBottom } from "../workspace/useStickToBottom";
import { EvalCaseForm } from "./EvalCaseForm";
import { type AgentDraft, publishState } from "./agentDraft";
import { runTestTurn } from "./agentsApi";
import { MAX_EVAL_CASES, isFinishedReply, prefillFromExchange } from "./evalModel";
import "./agentTest.css";

export interface TestEntry {
  id: number;
  role: "user" | "agent";
  text: string;
  citations?: ChatCitationDto[];
  toolCalls?: readonly ToolCallTrace[];
  failed?: boolean;
  stopped?: boolean;
  cutOff?: boolean;
  /** The reply was withdrawn; only the reason is kept. */
  retracted?: Retraction | null;
  /** True while the reply is still streaming. */
  pending?: boolean;
}

export interface TestPanelProps {
  api: RantaiApi;
  agent: AgentDto;
  /** The editor's live settings; every turn runs these, saved or not. */
  draft: AgentDraft;
  hasUnsaved: boolean;
  evalCaseCount?: number;
  onEvalCaseCreated?: () => void;
  onOpenEvals?: () => void;
  /** How the saved test cases stand, above the message box. */
  savedTests?: ReactNode;
}

/** What the sandbox is running: the published version only when nothing differs from it. */
export function testTarget(
  agent: AgentDto,
  hasUnsaved: boolean,
): { label: string; edited: boolean } {
  const edited = hasUnsaved || agent.hasUnpublishedChanges === true;
  if (publishState(agent, false).kind === "published" && !edited) {
    return { label: `Testing live v${agent.version}`, edited: false };
  }
  return { label: "Testing the draft", edited };
}

/** Earlier exchanges that got a reply, in the shape the test route replays as context. */
export function testHistory(log: readonly TestEntry[]): TestHistoryTurn[] {
  const out: TestHistoryTurn[] = [];
  log.forEach((m, i) => {
    const reply = log[i + 1];
    if (m.role !== "user" || reply?.role !== "agent") return;
    if (!reply.text || reply.failed || reply.pending || reply.stopped || reply.retracted) return;
    out.push({ role: "user", content: m.text }, { role: "assistant", content: reply.text });
  });
  return out;
}

const isAbort = (err: unknown) => err instanceof Error && err.name === "AbortError";

/**
 * An ephemeral multi-turn sandbox over `POST /v1/agents/{id}/test`, running the live draft with
 * real retrieval and citations. Nothing lands in Recents; Reset starts over.
 */
export function TestPanel({
  api,
  agent,
  draft,
  hasUnsaved,
  evalCaseCount = 0,
  onEvalCaseCreated,
  onOpenEvals,
  savedTests,
}: TestPanelProps) {
  const [input, setInput] = useState("");
  const [log, setLog] = useState<TestEntry[]>([]);
  const [busy, setBusy] = useState(false);
  const [savingAt, setSavingAt] = useState<number | null>(null);
  const [savedIds, setSavedIds] = useState<ReadonlySet<number>>(new Set());
  const abort = useRef<AbortController | null>(null);
  // A turn still streaming when Reset is pressed must not write into the new conversation.
  const generation = useRef(0);
  const end = useRef<HTMLLIElement>(null);
  useStickToBottom(end, log);
  useEffect(() => () => abort.current?.abort(), []);

  const reset = () => {
    abort.current?.abort();
    generation.current += 1;
    setLog([]);
    setBusy(false);
    setSavingAt(null);
    setSavedIds(new Set());
  };

  const send = (raw: string) => {
    const text = raw.trim();
    if (!text || busy) return;
    const history = testHistory(log);
    const base = log.length;
    const replyId = base + 1;
    const gen = generation.current;
    setLog((l) => [
      ...l,
      { id: base, role: "user", text },
      { id: replyId, role: "agent", text: "", pending: true },
    ]);
    setInput("");
    setBusy(true);
    const controller = new AbortController();
    abort.current = controller;
    const patch = (change: Partial<TestEntry>) => {
      if (gen !== generation.current) return;
      setLog((l) => l.map((m) => (m.id === replyId ? { ...m, ...change } : m)));
    };
    runTestTurn(
      api,
      agent.id,
      draft,
      text,
      history,
      ({ reply, ...update }) => patch({ text: reply, ...update }),
      controller.signal,
    )
      .then((r) => {
        patch({ toolCalls: r.toolCalls, cutOff: r.cutOff });
        if (r.failed) patch({ failed: true, text: r.reason || r.reply || "The test run failed." });
      })
      .catch((err) =>
        patch(
          isAbort(err)
            ? { stopped: true }
            : { failed: true, text: "Couldn't reach the agent. Try again." },
        ),
      )
      .finally(() => {
        patch({ pending: false });
        if (gen === generation.current) setBusy(false);
      });
  };

  const submit = (e: FormEvent) => {
    e.preventDefault();
    send(input);
  };

  const target = testTarget(agent, hasUnsaved);
  const starters = draft.openingQuestions.map((q) => q.trim()).filter(Boolean);
  return (
    <>
      <div className="ag-test__bar">
        <span className="ag-test__target">
          <span className={cx("ag-test__dot", target.edited && "is-edited")} aria-hidden="true" />
          {target.label}
        </span>
        <Button
          variant="ghost"
          size="sm"
          disabled={log.length === 0}
          icon={<Icon name="history" size={13} />}
          onClick={reset}
        >
          Reset
        </Button>
      </div>
      <ol className="ag-talk__log" aria-label="Test conversation" aria-live="polite">
        {log.length === 0 ? (
          <li className="ag-test__empty">
            <span className="ag-muted">
              Try {agent.name} with your current edits. Nothing is saved to chats.
            </span>
            {starters.length > 0 ? (
              <span className="ag-test__starters" aria-label="Opening questions">
                {starters.map((q) => (
                  <button
                    key={q}
                    type="button"
                    className="ag-test__starter"
                    onClick={() => send(q)}
                  >
                    {q}
                  </button>
                ))}
              </span>
            ) : null}
          </li>
        ) : null}
        {log.map((m, i) => (
          <TestMessage
            key={m.id}
            entry={m}
            disabled={busy}
            save={
              isFinishedReply(m) && !busy
                ? {
                    state: savedIds.has(m.id) ? "saved" : savingAt === m.id ? "open" : "idle",
                    atLimit: evalCaseCount >= MAX_EVAL_CASES,
                    onStart: () => setSavingAt(m.id),
                    ...(onOpenEvals ? { onOpenEvals } : {}),
                    form:
                      savingAt === m.id ? (
                        <SaveCaseForm
                          api={api}
                          agentId={agent.id}
                          log={log}
                          replyIndex={i}
                          onSaved={() => {
                            setSavingAt(null);
                            setSavedIds((prev) => new Set(prev).add(m.id));
                            onEvalCaseCreated?.();
                          }}
                          onCancel={() => setSavingAt(null)}
                        />
                      ) : null,
                  }
                : undefined
            }
            onApproveTool={async (req) => {
              const executed = await approveToolRequest(api, req, { execute: true });
              if (!executed) {
                send("Proceed with the approved tool call.");
              }
              return executed;
            }}
            onDenyTool={(req) => denyToolRequest(api, req)}
          />
        ))}
        <li ref={end} className="ag-talk__end" aria-hidden="true" />
      </ol>
      {savedTests}
      <form className="ag-ask" onSubmit={submit}>
        <input
          value={input}
          onChange={(e) => setInput(e.target.value)}
          placeholder={`Message ${agent.name}…`}
          aria-label="Test message"
        />
        {busy ? (
          <Button
            variant="secondary"
            size="sm"
            iconOnly
            aria-label="Stop"
            icon={<span className="ag-test__stop" aria-hidden="true" />}
            onClick={() => abort.current?.abort()}
          />
        ) : (
          <Button
            type="submit"
            variant="primary"
            size="sm"
            iconOnly
            aria-label="Send test message"
            disabled={!input.trim()}
            icon={<Icon name="arrow-up" size={15} />}
          />
        )}
      </form>
    </>
  );
}

/** One sandbox turn; agent replies carry inline citation pills, tool traces, and MCP approvals. */
export interface SaveCaseAction {
  state: "idle" | "open" | "saved";
  atLimit: boolean;
  onStart: () => void;
  onOpenEvals?: () => void;
  form: ReactNode;
}

function SaveCaseRow({ save }: { save: SaveCaseAction }) {
  if (save.state === "open") return <>{save.form}</>;
  if (save.state === "saved") {
    return (
      <span className="ag-test__saved">
        <Icon name="check" size={13} />
        Saved
        {save.onOpenEvals ? (
          <button type="button" className="ag-test__link" onClick={save.onOpenEvals}>
            View tests
          </button>
        ) : null}
      </span>
    );
  }
  return (
    <span className="ag-test__actions">
      <button
        type="button"
        className="ag-test__link"
        disabled={save.atLimit}
        title={save.atLimit ? `An agent can have up to ${MAX_EVAL_CASES} test cases.` : undefined}
        onClick={save.onStart}
      >
        Save as test case
      </button>
    </span>
  );
}

function SaveCaseForm({
  api,
  agentId,
  log,
  replyIndex,
  onSaved,
  onCancel,
}: {
  api: RantaiApi;
  agentId: string;
  log: readonly TestEntry[];
  replyIndex: number;
  onSaved: () => void;
  onCancel: () => void;
}) {
  const prefill = prefillFromExchange(log, replyIndex);
  if (!prefill) return null;
  return (
    <EvalCaseForm
      api={api}
      agentId={agentId}
      mode={{ kind: "prefill", prefill }}
      onSaved={onSaved}
      onCancel={onCancel}
    />
  );
}

export function TestMessage({
  entry: m,
  disabled = false,
  save,
  onApproveTool,
  onDenyTool,
}: {
  entry: TestEntry;
  disabled?: boolean;
  /** Present on finished replies that can become a test case. */
  save?: SaveCaseAction | undefined;
  onApproveTool?: (
    req: McpApprovalRequest,
  ) => Promise<import("@rantai/api-client").McpInvocationDto | null | undefined>;
  onDenyTool?: (req: McpApprovalRequest) => Promise<void>;
}) {
  const [active, setActive] = useState<number | null>(null);
  if (m.role === "user") return <li className="ag-msg ag-msg--user">{m.text}</li>;
  const trace = m.toolCalls && m.toolCalls.length > 0 ? <ToolTrace calls={m.toolCalls} /> : null;
  const approvals =
    onApproveTool && m.toolCalls
      ? m.toolCalls
          .filter((c) => c.approvalRequest)
          .map((c) =>
            c.approvalRequest ? (
              <ApprovalRequestCard
                key={`appr-${c.callId}`}
                request={c.approvalRequest}
                disabled={disabled}
                onApprove={onApproveTool}
                onDeny={onDenyTool}
              />
            ) : null,
          )
      : null;
  if (m.retracted) {
    return (
      <li className="ag-msg ag-msg--agent">
        <output className="msg__retracted">
          <Icon name="shield" size={15} />
          <span>{retractionNotice(m.retracted.reasonCode)}</span>
        </output>
      </li>
    );
  }
  if (m.failed) {
    return (
      <li className="ag-msg ag-msg--failed">
        {trace}
        {approvals}
        {m.text}
      </li>
    );
  }
  if (!m.text) {
    return (
      <li className="ag-msg ag-msg--thinking">
        {trace}
        {approvals}
        {m.pending ? (
          <output className="ag-test__thinking">
            <span className="ag-test__pulse" aria-hidden="true">
              <i />
              <i />
              <i />
            </span>
            Thinking…
          </output>
        ) : (
          <span>{m.stopped ? "Stopped." : "No reply."}</span>
        )}
      </li>
    );
  }
  const citations = m.citations ?? [];
  return (
    <li className="ag-msg ag-msg--agent">
      <div className="ag-msg__body">
        {trace}
        {approvals}
        {citations.length > 0 ? (
          <>
            <div className="ag-md">
              <CitedMarkdown
                source={m.text}
                citations={citations}
                activeSource={active}
                onOpenSource={setActive}
              />
            </div>
            <SourcesCard
              text={m.text}
              citations={citations}
              activeSource={active}
              onOpenSource={setActive}
            />
          </>
        ) : (
          <MarkdownBody source={m.text} className="ag-md" />
        )}
        {m.stopped ? <span className="ag-muted">Stopped.</span> : null}
        {m.cutOff ? (
          <span className="ag-muted">Cut off: the answer reached the model's length limit.</span>
        ) : null}
        {save ? <SaveCaseRow save={save} /> : null}
      </div>
    </li>
  );
}
