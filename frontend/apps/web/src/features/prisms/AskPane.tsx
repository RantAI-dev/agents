import type { CodeLanguage, PrismKind, RantaiApi } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { type FormEvent, useEffect, useRef, useState } from "react";
import { askAgentToEdit } from "./quickEdit";

interface EditEntry {
  id: number;
  instruction: string;
  /** Null while the agent is working. */
  outcome: string | null;
  failed?: boolean;
}

export interface AskPaneProps {
  api: RantaiApi;
  prism: { id: string; title: string };
  kind: PrismKind;
  body: string;
  nextVersion: number;
  /** The model that wrote the viewed version, when an AI did. */
  model?: string | null | undefined;
  /** Stored runtime language for `code` Prisms. */
  language?: CodeLanguage | null | undefined;
  /** Stored entry file (e.g. `main.py`) for `code` Prisms. */
  entryFile?: string | null | undefined;
  /** Called after a new version was saved, with its number. */
  onSaved: (version: number) => void;
}

const SUGGESTIONS = ["Make the headline punchier", "Tighten the copy", "Use a darker theme"];

/** Plain-language edits: the agent rewrites the viewed version and the result is saved as new. */
export function AskPane({
  api,
  prism,
  kind,
  body,
  nextVersion,
  model,
  language,
  entryFile,
  onSaved,
}: AskPaneProps) {
  const [input, setInput] = useState("");
  const [log, setLog] = useState<EditEntry[]>([]);
  const [busy, setBusy] = useState(false);
  const abort = useRef<AbortController | null>(null);
  useEffect(() => () => abort.current?.abort(), []);

  const send = (text: string) => {
    const instruction = text.trim();
    if (!instruction || busy) return;
    const id = log.length;
    setLog((l) => [...l, { id, instruction, outcome: null }]);
    setInput("");
    setBusy(true);
    const controller = new AbortController();
    abort.current = controller;
    const finish = (outcome: string, failed = false) =>
      setLog((l) => l.map((e) => (e.id === id ? { ...e, outcome, failed } : e)));
    void askAgentToEdit(
      api,
      prism,
      kind,
      body,
      instruction,
      controller.signal,
      nextVersion - 1,
      model,
      language,
      entryFile,
    ).then((r) => {
      if (r.kind === "saved") {
        finish(`Saved as v${r.version.version}.`);
        onSaved(r.version.version);
      } else if (r.kind === "unchanged") {
        finish("No changes were needed.");
      } else {
        finish(r.message, true);
      }
      setBusy(false);
    });
  };

  const submit = (e: FormEvent) => {
    e.preventDefault();
    send(input);
  };

  return (
    <div className="pz-ask">
      <ol className="pz-ask__log" aria-label="Edit requests" aria-live="polite">
        {log.length === 0 ? (
          <li className="pz-ask__hint">
            <Icon name="sparkle" size={13} />
            <span>
              Describe a change. The agent edits this version and saves it as v{nextVersion}.
            </span>
          </li>
        ) : null}
        {log.map((e) => (
          <li key={e.id} className="pz-ask__entry">
            <span className="pz-ask__said">{e.instruction}</span>
            <span className={e.failed ? "pz-ask__out pz-ask__out--failed" : "pz-ask__out"}>
              {e.outcome ?? "Editing…"}
            </span>
          </li>
        ))}
      </ol>
      {log.length === 0 ? (
        <div className="pz-ask__chips" aria-label="Suggestions">
          {SUGGESTIONS.map((s) => (
            <button key={s} type="button" className="pz-chip" onClick={() => send(s)}>
              {s}
            </button>
          ))}
        </div>
      ) : null}
      <form className="pz-ask__composer" onSubmit={submit}>
        <textarea
          rows={3}
          value={input}
          placeholder="Ask agent to edit…"
          aria-label="Ask agent to edit"
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              send(input);
            }
          }}
        />
        <Button
          type="submit"
          variant="primary"
          size="sm"
          disabled={busy || !input.trim()}
          icon={<Icon name="arrow-up" size={14} />}
        >
          {busy ? "Editing…" : "Edit"}
        </Button>
      </form>
    </div>
  );
}
