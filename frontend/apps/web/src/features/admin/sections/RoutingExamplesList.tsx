import type { RantaiApi, RoutingExample } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import { useState } from "react";
import { HIDDEN_AGENT } from "../routingTests";
import { testFailure } from "../routingTestsApi";

/** The examples this workspace added, each removable on its own. */
export function RoutingExamplesList({
  api,
  examples,
  onChanged,
}: {
  api: RantaiApi;
  examples: readonly RoutingExample[];
  onChanged: () => void;
}) {
  const [removing, setRemoving] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  if (examples.length === 0) return null;

  const remove = async (id: string) => {
    setRemoving(id);
    setError(null);
    try {
      await api.deleteRoutingExample(id);
      onChanged();
    } catch (err) {
      setError(testFailure(err));
    } finally {
      setRemoving(null);
    }
  };

  return (
    <section className="aip-sub" aria-label="Examples you added">
      <h3 className="aip-sub__title">Examples you added</h3>
      {error ? (
        <p className="rt-note is-bad" role="alert">
          {error}
        </p>
      ) : null}
      <ul className="aip-list">
        {examples.map((e) => (
          <li key={e.id} className="rt-row">
            <div className="rt-row__main">
              <span className="rt-row__message">{e.text}</span>
              <span className="rt-row__note">{e.agentName ?? HIDDEN_AGENT}</span>
            </div>
            <Button
              size="sm"
              variant="ghost"
              disabled={removing !== null}
              aria-label={`Remove example: ${e.text}`}
              onClick={() => void remove(e.id)}
            >
              {removing === e.id ? "Removing…" : "Remove"}
            </Button>
          </li>
        ))}
      </ul>
    </section>
  );
}
