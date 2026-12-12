// The conversation that changes a draft: one request, what it changed, and a way back.
import type { RantaiApi } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import {
  type Dispatch,
  type FormEvent,
  type SetStateAction,
  useEffect,
  useRef,
  useState,
} from "react";
import { useStickToBottom } from "../workspace/useStickToBottom";
import type { AgentDraft } from "./agentDraft";
import { type BuildStep, buildStep, draftWithAi, mergeDraft } from "./aiDraft";
import type { DraftChange } from "./buildRequest";

export interface BuildEntry {
  id: number;
  request: string;
  /** Null while the assistant is still drafting. */
  result: { changes: readonly DraftChange[]; summary: string } | null;
  /** The draft around the change; absent on the request that created the agent. */
  step?: BuildStep & { generation: number };
  /** `late`: the draft was replaced before the answer came, so it was left alone. */
  ended?: "undone" | "late";
}

export interface BuildPanelProps {
  api: RantaiApi;
  draft: AgentDraft;
  onDraftChange: Dispatch<SetStateAction<AgentDraft>>;
  /** Moves when another version replaces the whole draft; earlier changes no longer apply to it. */
  generation?: number;
  /** The request a new agent was made from. */
  initialLog?: BuildEntry[] | undefined;
  /** Shows the instructions the last change rewrote. */
  onShowInstructions: () => void;
}

export function BuildPanel({
  api,
  draft,
  onDraftChange,
  generation = 0,
  initialLog = [],
  onShowInstructions,
}: BuildPanelProps) {
  const [input, setInput] = useState("");
  const [log, setLog] = useState<BuildEntry[]>(initialLog);
  const [busy, setBusy] = useState(false);
  const field = useRef<HTMLInputElement>(null);
  const end = useRef<HTMLLIElement>(null);
  useStickToBottom(end, log);
  const latest = useRef({ draft, generation });
  useEffect(() => {
    latest.current = { draft, generation };
  }, [draft, generation]);
  const edit = (id: number, change: Partial<BuildEntry>) =>
    setLog((l) => l.map((entry) => (entry.id === id ? { ...entry, ...change } : entry)));

  const submit = (e: FormEvent) => {
    e.preventDefault();
    const request = input.trim();
    if (!request || busy) return;
    const id = log.length;
    setLog((l) => [...l, { id, request, result: null }]);
    setInput("");
    setBusy(true);
    void draftWithAi(api, draft, request).then((result) => {
      setBusy(false);
      const now = latest.current;
      if (now.generation !== generation) {
        edit(id, { result, ended: "late" });
        return;
      }
      const step = buildStep(draft, result.draft, now.draft);
      onDraftChange((current) => mergeDraft(step.before, step.after, current));
      edit(id, {
        // The summary speaks of changes; with all of them left out it would claim what isn't so.
        result: {
          summary: result.changes.length > 0 && step.changes.length === 0 ? "" : result.summary,
          changes: step.changes,
        },
        step: { ...step, generation },
      });
    });
  };

  // Only the newest change: an older one may be what a later one was built on.
  const newest = [...log]
    .reverse()
    .find((e) => e.step?.generation === generation && !e.ended && changed(e));
  const undo = ({ id, step }: BuildEntry) => {
    if (!step) return;
    onDraftChange((now) => mergeDraft(step.after, step.before, now));
    edit(id, { ended: "undone" });
    field.current?.focus();
  };

  return (
    <>
      <ol className="ag-talk__log" aria-label="Build changes" aria-live="polite">
        {log.length === 0 ? (
          <li className="ag-talk__hint">
            Describe a change, like "make answers short and cite sources".
          </li>
        ) : null}
        {log.map((entry) => (
          <li key={entry.id} className="ag-build">
            <span className="ag-msg ag-msg--user">{entry.request}</span>
            {entry.result === null ? (
              <span className="ag-muted">Drafting…</span>
            ) : (
              <>
                <b>{outcome(entry)}</b>
                {entry.result.summary && !entry.ended ? <p>{entry.result.summary}</p> : null}
                {changed(entry) && !entry.ended ? (
                  <ChangeList changes={entry.result.changes} onlyNew={!entry.step} />
                ) : null}
                {entry === newest || (rewrote(entry) && !entry.ended) ? (
                  <span className="ag-build__actions">
                    {entry === newest ? (
                      <Button
                        variant="ghost"
                        size="sm"
                        disabled={busy}
                        icon={<Icon name="history" size={14} />}
                        onClick={() => undo(entry)}
                      >
                        Undo
                      </Button>
                    ) : null}
                    {rewrote(entry) && !entry.ended ? (
                      <Button variant="ghost" size="sm" onClick={onShowInstructions}>
                        See instructions
                      </Button>
                    ) : null}
                  </span>
                ) : null}
              </>
            )}
          </li>
        ))}
        <li ref={end} className="ag-talk__end" aria-hidden="true" />
      </ol>
      <form className="ag-ask" onSubmit={submit}>
        <input
          ref={field}
          value={input}
          onChange={(e) => setInput(e.target.value)}
          placeholder="Describe a change…"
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
    </>
  );
}

const changed = (entry: BuildEntry) => (entry.result?.changes.length ?? 0) > 0;
const rewrote = (entry: BuildEntry) =>
  entry.result?.changes.some((change) => change.label === "Instructions") ?? false;

function outcome(entry: BuildEntry): string {
  if (entry.ended === "undone") return "Undone.";
  if (entry.ended === "late") return "Not applied. The draft was replaced while this was written.";
  if (!changed(entry)) return "Nothing changed.";
  return entry.step ? "Updated the draft." : "Made the first draft.";
}

export function ChangeList({
  changes,
  onlyNew = false,
}: {
  changes: readonly DraftChange[];
  /** A first draft replaced nothing, so the old values would only be noise. */
  onlyNew?: boolean;
}) {
  return (
    <dl className="ag-diff" aria-label="What changed">
      {changes.map((c) => (
        <div key={`${c.label}-${c.to}`}>
          <dt>{c.label}</dt>
          <dd>
            {c.from && !onlyNew ? (
              <>
                <del>{c.from}</del>{" "}
              </>
            ) : null}
            <ins>{c.to || "Empty"}</ins>
          </dd>
        </div>
      ))}
    </dl>
  );
}
