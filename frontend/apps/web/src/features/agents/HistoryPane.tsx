import type { AgentDto, AgentVersionDto, RantaiApi } from "@rantai/api-client";
import { Badge, Button, EmptyState, Icon, Segmented, cx } from "@rantai/ui";
import { Fragment, useEffect, useRef, useState } from "react";
import { type Resource, failureCopy, failureOf, settle } from "../../lib/resource";
import { ChangeList } from "./EditorSidePanel";
import type { AgentDraft } from "./agentDraft";
import {
  configChanges,
  formatPublishedAt,
  promptDiff,
  snapshotOf,
  versionMeta,
} from "./agentHistory";
import { isDraftConflict, loadVersions, rollbackToVersion } from "./agentsApi";
import "./agentHistory.css";

type CompareWith = "live" | "draft";

const SIGN = { same: " ", add: "+", del: "−", change: "~" } as const;

export interface HistoryPaneProps {
  api: RantaiApi;
  agent: AgentDto;
  draft: AgentDraft;
  hasUnsaved: boolean;
  onRolledBack: (agent: AgentDto) => void;
  /** Someone saved a newer draft, which this rollback would have replaced. */
  onConflict: () => void;
  /** Preloaded versions (tests); otherwise fetched on mount and after each publish. */
  initialVersions?: AgentVersionDto[];
  /** A version expanded on first render (tests). */
  initialOpen?: string;
}

/** Every published version, newest first, with an inspector and a guarded rollback. */
export function HistoryPane({
  api,
  agent,
  draft,
  hasUnsaved,
  onRolledBack,
  onConflict,
  initialVersions,
  initialOpen,
}: HistoryPaneProps) {
  const [versions, setVersions] = useState<Resource<AgentVersionDto[]>>(
    initialVersions
      ? { kind: "ready", data: [...initialVersions].sort((a, b) => b.version - a.version) }
      : { kind: "loading" },
  );
  const [open, setOpen] = useState<string | null>(initialOpen ?? null);
  const [confirming, setConfirming] = useState<string | null>(null);
  const [rolling, setRolling] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const preloaded = useRef(Boolean(initialVersions));

  // Refetch whenever the live version moves (a publish or a rollback).
  const liveId = agent.publishedVersionId ?? null;
  // biome-ignore lint/correctness/useExhaustiveDependencies: liveId is the refetch signal
  useEffect(() => {
    if (preloaded.current) {
      preloaded.current = false;
      return;
    }
    let active = true;
    void settle(() => loadVersions(api, agent.id)).then((r) => {
      if (active) setVersions(r);
    });
    return () => {
      active = false;
    };
  }, [api, agent.id, liveId]);

  const rollback = (v: AgentVersionDto) => {
    setRolling(v.id);
    setError(null);
    rollbackToVersion(api, agent.id, v.id, agent.draftRevision)
      .then((updated) => {
        setConfirming(null);
        setOpen(null);
        onRolledBack(updated);
      })
      .catch((err) => {
        if (isDraftConflict(err)) onConflict();
        else setError(`Couldn't roll back. ${failureOf(err).message}`);
      })
      .finally(() => setRolling(null));
  };

  if (versions.kind === "loading") {
    return (
      <div className="ag-pane">
        <span className="ag-muted">Loading versions…</span>
      </div>
    );
  }
  if (versions.kind === "error") {
    return (
      <div className="ag-pane">
        <EmptyState
          icon="alert"
          title="History didn't load"
          description={failureCopy(versions.reason)}
        />
      </div>
    );
  }
  if (versions.data.length === 0) {
    return (
      <div className="ag-pane">
        <EmptyState
          icon="history"
          title="No published versions yet"
          description="Each publish saves a version you can inspect and restore."
        />
      </div>
    );
  }

  const live = versions.data.find((v) => v.isLive) ?? null;
  const next = (versions.data[0]?.version ?? agent.version) + 1;
  return (
    <div className="ag-pane">
      {error ? (
        <p className="ag-error" role="alert">
          {error}
        </p>
      ) : null}
      <ol className="ag-hist" aria-label="Published versions">
        {versions.data.map((v) => (
          <li key={v.id} className={cx("ag-hist__row", v.isLive && "is-live")}>
            <div className="ag-hist__head">
              <span className="ag-hist__v">v{v.version}</span>
              {v.isLive ? (
                <Badge tone="success" dot>
                  Live
                </Badge>
              ) : null}
              <span className="ag-hist__summary">{v.changeSummary || "Published update"}</span>
              <Button
                variant="ghost"
                size="sm"
                aria-expanded={open === v.id}
                aria-controls={`ag-hist-${v.id}`}
                icon={<Icon name={open === v.id ? "chevron-down" : "chevron-right"} size={13} />}
                onClick={() => setOpen(open === v.id ? null : v.id)}
              >
                Inspect
              </Button>
            </div>
            <div className="ag-hist__meta">
              <span>
                {v.publishedByName || "Someone"} · {formatPublishedAt(v.createdAt)}
              </span>
              <span className="ag-hist__chips">
                {versionMeta(v).map((m) => (
                  <span key={m}>{m}</span>
                ))}
              </span>
            </div>
            {open === v.id ? (
              <VersionInspector version={v} live={live} draft={draft} hasUnsaved={hasUnsaved} />
            ) : null}
            {v.isLive ? null : confirming === v.id ? (
              <fieldset
                className="ag-hist__confirm"
                aria-label={`Confirm rollback to v${v.version}`}
              >
                <span>
                  Publish v{v.version}'s settings as v{next}? Live users switch right away.
                  {hasUnsaved ? " Your unsaved edits will be replaced." : ""}
                </span>
                <span className="ag-hist__actions">
                  <Button size="sm" variant="ghost" onClick={() => setConfirming(null)}>
                    Cancel
                  </Button>
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={rolling !== null}
                    onClick={() => rollback(v)}
                  >
                    {rolling === v.id ? "Rolling back…" : `Roll back to v${v.version}`}
                  </Button>
                </span>
              </fieldset>
            ) : (
              <div className="ag-hist__foot">
                <Button
                  size="sm"
                  icon={<Icon name="history" size={13} />}
                  disabled={rolling !== null}
                  onClick={() => setConfirming(v.id)}
                >
                  Rollback to v{v.version}
                </Button>
              </div>
            )}
          </li>
        ))}
      </ol>
    </div>
  );
}

function VersionInspector({
  version,
  live,
  draft,
  hasUnsaved,
}: {
  version: AgentVersionDto;
  live: AgentVersionDto | null;
  draft: AgentDraft;
  hasUnsaved: boolean;
}) {
  const canLive = live !== null && live.id !== version.id;
  const [against, setAgainst] = useState<CompareWith>(canLive ? "live" : "draft");
  const mode = canLive ? against : "draft";
  const other = snapshotOf(mode === "live" && live ? live : draft);
  const mine = snapshotOf(version);
  const otherLabel = mode === "live" && live ? `Live v${live.version}` : "Draft";
  const changes = configChanges(other, mine);
  const prompt = promptDiff(other.systemPrompt, mine.systemPrompt);
  const promptChanged = prompt.some((l) => l.kind !== "same");
  return (
    <div className="ag-hist__inspect" id={`ag-hist-${version.id}`}>
      <div className="ag-hist__compare">
        <span className="ag-label">Compare with</span>
        {canLive ? (
          <Segmented
            label="Compare with"
            options={[
              { value: "live", label: `Live v${live?.version ?? ""}` },
              { value: "draft", label: hasUnsaved ? "Draft (unsaved)" : "Draft" },
            ]}
            value={against}
            onChange={setAgainst}
          />
        ) : (
          <span className="ag-muted">
            {hasUnsaved ? "Current draft (unsaved)" : "Current draft"}
          </span>
        )}
      </div>
      {changes.length === 0 && !promptChanged ? (
        <p className="ag-note">
          Same settings as {mode === "live" ? otherLabel : "the current draft"}.
        </p>
      ) : (
        <>
          <p className="ag-hist__legend">
            <span className="ag-hist__del">− {otherLabel}</span>
            <span className="ag-hist__add">+ v{version.version}</span>
          </p>
          {changes.length > 0 ? <ChangeList changes={changes} /> : null}
        </>
      )}
      <div className="ag-field">
        <span>Instructions{promptChanged ? "" : " (unchanged)"}</span>
        <pre className="ag-hist__prompt" aria-label={`Instructions in v${version.version}`}>
          {prompt.map((l, i) => (
            <span
              // biome-ignore lint/suspicious/noArrayIndexKey: diff lines repeat and have no identity
              key={i}
              className={cx("ag-hist__line", l.kind !== "same" && `is-${l.kind}`)}
            >
              <span className="ag-hist__sign" aria-hidden="true">
                {SIGN[l.kind]}
              </span>
              <span>
                {l.words
                  ? l.words.map((w, j) =>
                      w.kind === "same" ? (
                        w.text
                      ) : (
                        // biome-ignore lint/suspicious/noArrayIndexKey: word runs have no identity
                        <Fragment key={j}>
                          {w.kind === "add" ? <ins>{w.text}</ins> : <del>{w.text}</del>}
                        </Fragment>
                      ),
                    )
                  : l.text || " "}
              </span>
            </span>
          ))}
        </pre>
      </div>
    </div>
  );
}
