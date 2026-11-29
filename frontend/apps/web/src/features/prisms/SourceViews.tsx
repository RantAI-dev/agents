import { cx } from "@rantai/ui";
import { lineDiff } from "../agents/agentHistory";
import "./prismRenderers.css";

/** Read-only source with a line gutter; React escapes every line, so nothing here is live. */
export function CodeView({ body, label }: { body: string; label: string }) {
  const lines = body.replace(/\n$/, "").split("\n");
  return (
    <div className="pc-src" aria-label={label}>
      <pre className="pc-src__pre">
        <code>
          {lines.map((line, i) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: position is the identity of a line
            <span key={i} className="pc-src__line" data-n={i + 1}>
              {line || "​"}
            </span>
          ))}
        </code>
      </pre>
    </div>
  );
}

export interface DiffStats {
  added: number;
  removed: number;
}

export function diffStats(before: string, after: string): DiffStats {
  let added = 0;
  let removed = 0;
  for (const l of lineDiff(before, after)) {
    if (l.kind === "add") added++;
    else if (l.kind === "del") removed++;
  }
  return { added, removed };
}

/** Line-by-line diff of the selected version against the one before it. */
export function DiffView({
  before,
  after,
  fromLabel,
  toLabel,
}: {
  before: string | null;
  after: string;
  fromLabel: string;
  toLabel: string;
}) {
  if (before === null) {
    return (
      <div className="pc-diff pc-diff--empty">
        <p className="pc-empty">{toLabel} is the first version, so there is nothing to compare.</p>
      </div>
    );
  }
  const rows = lineDiff(before.replace(/\n$/, ""), after.replace(/\n$/, ""));
  const stats = diffStats(before, after);
  let oldN = 0;
  let newN = 0;
  return (
    <div className="pc-diff" aria-label={`Changes from ${fromLabel} to ${toLabel}`}>
      <div className="pc-diff__head">
        <span className="rai-mono">
          {fromLabel} → {toLabel}
        </span>
        <span className="pc-diff__add">+{stats.added}</span>
        <span className="pc-diff__del">−{stats.removed}</span>
        {stats.added + stats.removed === 0 ? <span className="pc-muted">No changes</span> : null}
      </div>
      <pre className="pc-diff__pre">
        <code>
          {rows.map((row, i) => {
            if (row.kind !== "add") oldN++;
            if (row.kind !== "del") newN++;
            const sign = row.kind === "add" ? "+" : row.kind === "del" ? "−" : " ";
            return (
              <span
                // biome-ignore lint/suspicious/noArrayIndexKey: a diff row is identified by its position
                key={i}
                className={cx("pc-diff__row", `pc-diff__row--${row.kind}`)}
              >
                <span className="pc-diff__n">{row.kind === "add" ? "" : oldN}</span>
                <span className="pc-diff__n">{row.kind === "del" ? "" : newN}</span>
                <span className="pc-diff__sign">{sign}</span>
                <span className="pc-diff__text">{row.text || "​"}</span>
              </span>
            );
          })}
        </code>
      </pre>
    </div>
  );
}
