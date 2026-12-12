import type { RantaiApi, RouterEngine, RoutingResult, RoutingTestCase } from "@rantai/api-client";
import { Button, SelectMenu, type SelectMenuOption } from "@rantai/ui";
import { type FormEvent, useRef, useState } from "react";
import {
  DEFAULT_CHOICE,
  type DefaultAgent,
  MAX_MESSAGE,
  toExpected,
  tryCopy,
} from "../routingTests";
import { testFailure } from "../routingTestsApi";

type TryState =
  | { kind: "idle" }
  | { kind: "busy" }
  | { kind: "done"; message: string; result: RoutingResult }
  | { kind: "error"; message: string };

/** Ask the router about one message, correct it if needed, and keep the answer as a test. */
export function RoutingTry({
  api,
  engine,
  fallback,
  choices,
  onSaved,
  onFix,
}: {
  api: RantaiApi;
  engine: RouterEngine | null;
  fallback: DefaultAgent;
  choices: ReadonlyArray<SelectMenuOption<string>>;
  onSaved: (cases: RoutingTestCase[]) => void;
  onFix: (test: RoutingTestCase) => void;
}) {
  const [text, setText] = useState("");
  const [state, setState] = useState<TryState>({ kind: "idle" });
  const [expected, setExpected] = useState(DEFAULT_CHOICE);
  const [saving, setSaving] = useState(false);
  const [note, setNote] = useState<{ ok: boolean; text: string; fix?: RoutingTestCase } | null>(
    null,
  );
  const input = useRef<HTMLInputElement>(null);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    const message = text.trim();
    if (!message || state.kind === "busy") return;
    setState({ kind: "busy" });
    setNote(null);
    try {
      const result = await api.tryRouting({ message, ...(engine ? { engine } : {}) });
      const picked = choices.find((c) => c.value === result.pickedAgentId);
      setExpected(picked?.value ?? DEFAULT_CHOICE);
      setState({ kind: "done", message, result });
    } catch (err) {
      setState({ kind: "error", message: testFailure(err) });
    }
  };

  const save = async () => {
    if (state.kind !== "done" || saving) return;
    setSaving(true);
    setNote(null);
    try {
      const page = await api.createRoutingTests({
        messages: [state.message],
        expected: toExpected(expected),
      });
      onSaved(page.data);
      const created = page.data[0];
      const missed = expected !== DEFAULT_CHOICE && state.result.pickedAgentId !== expected;
      setNote({
        ok: true,
        text: missed ? "Saved. Auto got this one wrong." : "Saved as a test.",
        ...(missed && created ? { fix: created } : {}),
      });
      setState({ kind: "idle" });
      setText("");
      input.current?.focus();
    } catch (err) {
      setNote({ ok: false, text: testFailure(err) });
    } finally {
      setSaving(false);
    }
  };

  const copy = state.kind === "done" ? tryCopy(state.result, fallback) : null;
  return (
    <div className="rt-try">
      <form className="rt-try__form" onSubmit={submit}>
        <input
          ref={input}
          className="field__input"
          aria-label="Message to try"
          placeholder="Type a message people would send"
          maxLength={MAX_MESSAGE}
          value={text}
          onChange={(e) => setText(e.target.value)}
        />
        <Button type="submit" disabled={!text.trim() || state.kind === "busy"}>
          {state.kind === "busy" ? "Asking…" : "Try"}
        </Button>
      </form>
      <div aria-live="polite">
        {copy && state.kind === "done" ? (
          <div className="rt-answer">
            <div className="rt-answer__copy">
              <b>{copy.headline}</b>
              <span>{copy.detail}</span>
            </div>
            <div className="rt-answer__save">
              <span>Should be</span>
              <SelectMenu<string>
                ariaLabel="Agent that should answer"
                value={expected}
                options={choices}
                disabled={saving}
                onChange={setExpected}
              />
              <Button size="sm" disabled={saving} onClick={() => void save()}>
                {saving ? "Saving…" : "Save as test"}
              </Button>
            </div>
          </div>
        ) : null}
        {state.kind === "error" ? <p className="rt-note is-bad">{state.message}</p> : null}
        {note ? (
          <p className={note.ok ? "rt-note" : "rt-note is-bad"}>
            {note.text} {note.fix ? <FixLink test={note.fix} onFix={onFix} /> : null}
          </p>
        ) : null}
      </div>
    </div>
  );
}

function FixLink({
  test,
  onFix,
}: { test: RoutingTestCase; onFix: (test: RoutingTestCase) => void }) {
  return (
    <button type="button" className="aip-link" onClick={() => onFix(test)}>
      Improve routing
    </button>
  );
}
