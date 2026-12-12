import type { RoutingTestCase } from "@rantai/api-client";
import { Badge, Button, SelectMenu, type SelectMenuOption } from "@rantai/ui";
import { type FormEvent, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import {
  type DefaultAgent,
  MAX_MESSAGE,
  canFix,
  choiceOf,
  groupCases,
  resultCopy,
  resultNote,
  toExpected,
} from "../routingTests";
import { testFailure } from "../routingTestsApi";

interface ListProps {
  api: RantaiApi;
  cases: readonly RoutingTestCase[];
  fallback: DefaultAgent;
  choices: ReadonlyArray<SelectMenuOption<string>>;
  onChanged: () => void;
  onFix: (test: RoutingTestCase) => void;
}

/** Saved tests under the agent each one expects; agents with a miss start open. */
export function RoutingTestsList({ cases, fallback, ...rest }: ListProps) {
  return (
    <div className="rt-groups">
      {groupCases(cases, fallback).map((group) => (
        <details key={group.key} open={group.passed < group.graded || undefined}>
          <summary>
            <span className="rt-groups__name">{group.name}</span>
            <span className="rt-groups__count">
              {group.graded > 0
                ? `${group.passed} of ${group.graded} right`
                : `${group.cases.length} ${group.cases.length === 1 ? "test" : "tests"}`}
            </span>
          </summary>
          <ul className="aip-list">
            {group.cases.map((c) => (
              <TestRow key={c.id} test={c} fallback={fallback} {...rest} />
            ))}
          </ul>
        </details>
      ))}
    </div>
  );
}

function TestRow({
  api,
  test,
  fallback,
  choices,
  onChanged,
  onFix,
}: Omit<ListProps, "cases"> & { test: RoutingTestCase }) {
  const [editing, setEditing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const act = async (work: () => Promise<unknown>) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      await work();
      setEditing(false);
      onChanged();
    } catch (err) {
      setError(testFailure(err));
    } finally {
      setBusy(false);
    }
  };

  const result = resultCopy(test.latestResult, fallback);
  const note = resultNote(test.latestResult);
  return (
    <li className="rt-row">
      {editing ? (
        <EditForm
          test={test}
          choices={choices}
          busy={busy}
          onCancel={() => {
            setEditing(false);
            setError(null);
          }}
          onSave={(message, expected) =>
            void act(() =>
              api.updateRoutingTest(test.id, { message, expected: toExpected(expected) }),
            )
          }
        />
      ) : (
        <>
          <div className="rt-row__main">
            <span className="rt-row__message">{test.message}</span>
            {note ? <span className="rt-row__note">{note}</span> : null}
          </div>
          <Badge tone={result.tone} dot>
            {result.label}
          </Badge>
          <div className="aip-row__actions">
            {canFix(test) ? (
              <Button
                size="sm"
                variant="ghost"
                disabled={busy}
                aria-label={`Fix routing for: ${test.message}`}
                onClick={() => onFix(test)}
              >
                Fix
              </Button>
            ) : null}
            <Button
              size="sm"
              variant="ghost"
              disabled={busy}
              aria-label={`Edit test: ${test.message}`}
              onClick={() => setEditing(true)}
            >
              Edit
            </Button>
            <Button
              size="sm"
              variant="ghost"
              disabled={busy}
              aria-label={`Delete test: ${test.message}`}
              onClick={() => void act(() => api.deleteRoutingTest(test.id))}
            >
              {busy ? "Deleting…" : "Delete"}
            </Button>
          </div>
        </>
      )}
      {error ? (
        <p className="rt-note is-bad" role="alert">
          {error}
        </p>
      ) : null}
    </li>
  );
}

function EditForm({
  test,
  choices,
  busy,
  onSave,
  onCancel,
}: {
  test: RoutingTestCase;
  choices: ReadonlyArray<SelectMenuOption<string>>;
  busy: boolean;
  onSave: (message: string, expected: string) => void;
  onCancel: () => void;
}) {
  const [message, setMessage] = useState(test.message);
  const [expected, setExpected] = useState(choiceOf(test.expected));
  const known = choices.some((c) => c.value === expected);
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (message.trim() && known) onSave(message.trim(), expected);
  };
  return (
    <form className="rt-edit" onSubmit={submit}>
      <input
        className="field__input"
        aria-label="Message"
        maxLength={MAX_MESSAGE}
        value={message}
        disabled={busy}
        onChange={(e) => setMessage(e.target.value)}
      />
      <SelectMenu<string>
        ariaLabel="Agent that should answer"
        value={expected}
        options={choices}
        disabled={busy}
        {...(known ? {} : { display: test.expectedAgentName ?? "Choose an agent" })}
        onChange={setExpected}
      />
      <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={onCancel}>
        Cancel
      </Button>
      <Button type="submit" size="sm" disabled={busy || !message.trim() || !known}>
        {busy ? "Saving…" : "Save"}
      </Button>
    </form>
  );
}
