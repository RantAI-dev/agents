import { Button, Modal, SelectMenu, type SelectMenuOption } from "@rantai/ui";
import { type FormEvent, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { parseLines, toExpected } from "../routingTests";
import { testFailure } from "../routingTestsApi";

/** Paste many messages that belong to one agent. */
export function RoutingTestsAdd({
  api,
  open,
  choices,
  onClose,
  onSaved,
}: {
  api: RantaiApi;
  open: boolean;
  choices: ReadonlyArray<SelectMenuOption<string>>;
  onClose: () => void;
  onSaved: () => void;
}) {
  const [text, setText] = useState("");
  const [expected, setExpected] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const parsed = parseLines(text);
  const count = parsed.messages.length;
  // The first specialist, since most tests check that one is found; the default is the fallback.
  const target = expected ?? choices[1]?.value ?? choices[0]?.value ?? "default";

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (saving || count === 0 || parsed.problem) return;
    setSaving(true);
    setError(null);
    try {
      await api.createRoutingTests({ messages: parsed.messages, expected: toExpected(target) });
      setText("");
      onSaved();
      onClose();
    } catch (err) {
      setError(testFailure(err, true));
    } finally {
      setSaving(false);
    }
  };

  const problem = parsed.problem ?? error;
  return (
    <Modal open={open} onClose={onClose} title="Add several tests">
      <form className="rt-add" onSubmit={submit}>
        <div className="field">
          <span className="field__label">Agent that should answer</span>
          <SelectMenu<string>
            ariaLabel="Agent that should answer"
            value={target}
            options={choices}
            disabled={saving}
            onChange={setExpected}
          />
        </div>
        <label className="field">
          <span className="field__label">Messages, one per line</span>
          <textarea
            className="field__input"
            rows={8}
            value={text}
            disabled={saving}
            onChange={(e) => {
              setText(e.target.value);
              setError(null);
            }}
          />
        </label>
        {problem ? (
          <p className="rt-note is-bad" role="alert">
            {problem}
          </p>
        ) : null}
        <div className="rt-add__foot">
          <Button type="button" variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button
            type="submit"
            variant="primary"
            disabled={saving || count === 0 || parsed.problem !== null}
          >
            {saving ? "Adding…" : count > 1 ? `Add ${count} tests` : "Add test"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}
