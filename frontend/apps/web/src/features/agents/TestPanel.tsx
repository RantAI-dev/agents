import type { AgentDto, RantaiApi } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { type FormEvent, useEffect, useRef, useState } from "react";
import { MarkdownBody } from "../workspace/MarkdownBody";
import { runTestTurn } from "./agentsApi";

interface TestEntry {
  id: number;
  role: "user" | "agent";
  text: string;
  failed?: boolean;
}

export interface TestPanelProps {
  api: RantaiApi;
  agent: AgentDto;
  hasUnsaved: boolean;
}

/** A multi-turn sandbox chat with the saved agent; Reset drops the chat and starts a new one. */
export function TestPanel({ api, agent, hasUnsaved }: TestPanelProps) {
  const [input, setInput] = useState("");
  const [log, setLog] = useState<TestEntry[]>([]);
  const [busy, setBusy] = useState(false);
  const chatId = useRef<string | null>(null);
  const abort = useRef<AbortController | null>(null);
  // A turn still streaming when Reset is pressed must not write into the new conversation.
  const generation = useRef(0);
  useEffect(() => () => abort.current?.abort(), []);

  const reset = () => {
    abort.current?.abort();
    generation.current += 1;
    chatId.current = null;
    setLog([]);
    setBusy(false);
  };

  const submit = (e: FormEvent) => {
    e.preventDefault();
    const text = input.trim();
    if (!text || busy) return;
    const base = log.length;
    const replyId = base + 1;
    const gen = generation.current;
    setLog((l) => [
      ...l,
      { id: base, role: "user", text },
      { id: replyId, role: "agent", text: "" },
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
      agent,
      text,
      (reply) => patch({ text: reply }),
      controller.signal,
      chatId.current,
    )
      .then((r) => {
        if (gen === generation.current) chatId.current = r.chatId;
        if (r.failed) patch({ failed: true, text: r.reply || "The test run failed." });
      })
      .catch(() => patch({ failed: true, text: "Couldn't reach the agent. Try again." }))
      .finally(() => {
        if (gen === generation.current) setBusy(false);
      });
  };

  return (
    <div className="ag-side__body">
      <div className="ag-test__bar">
        {hasUnsaved ? (
          <p className="ag-note">Tests run the saved version. Save draft to test your changes.</p>
        ) : (
          <span className="ag-muted">Testing the saved version</span>
        )}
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
                  : "ag-msg ag-msg--agent"
            }
          >
            {m.role === "agent" && m.text && !m.failed ? (
              <MarkdownBody source={m.text} className="ag-md" />
            ) : (
              <span>{m.text || "…"}</span>
            )}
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
