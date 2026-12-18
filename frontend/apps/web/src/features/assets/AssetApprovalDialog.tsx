import type { ApprovalArtifact } from "@rantai/api-client";
import { Button, Modal } from "@rantai/ui";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import {
  type ApprovalDeps,
  type ApprovalFlow,
  type ApprovalState,
  createApprovalFlow,
} from "./approvalFlow";
import { type ApprovalKind, NOTICE_COPY, approvalLines, versionList } from "./assetCopy";
import "./assets.css";

/** One approval flow for the life of a component; `send` always sees the latest props. */
export function useApprovalFlow<R>(deps: ApprovalDeps<R>): [ApprovalFlow<R>, ApprovalState<R>] {
  const latest = useRef(deps);
  latest.current = deps;
  const [flow] = useState(() =>
    createApprovalFlow<R>({
      ...deps,
      send: (token, key) => latest.current.send(token, key),
    }),
  );
  const state = useSyncExternalStore(flow.subscribe, flow.get, flow.get);
  return [flow, state];
}

const SHOWN_ARTIFACTS = 5;

export interface ConfirmBody {
  title: string;
  lines: readonly string[];
  artifacts?: readonly ApprovalArtifact[];
  artifactCount?: number;
}

export interface AssetConfirmDialogProps extends ConfirmBody {
  open: boolean;
  /** Reading the impact; the confirm button waits for it. */
  checking?: boolean;
  busy?: boolean;
  notice?: string | null;
  error?: string | null;
  /** Nothing to confirm any more (no permission, gone): only Close remains. */
  ended?: boolean;
  confirmLabel: string;
  busyLabel: string;
  danger?: boolean;
  onConfirm: () => void;
  onClose: () => void;
}

/** A plain-words confirmation: what changes, which artifacts it touches, one explicit button. */
export function AssetConfirmDialog(props: AssetConfirmDialogProps) {
  const { open, title, lines, artifacts = [], checking = false, busy = false } = props;
  const more =
    (props.artifactCount ?? artifacts.length) - Math.min(artifacts.length, SHOWN_ARTIFACTS);
  return (
    <Modal open={open} onClose={props.onClose} title={title} className="asset-confirm">
      <div className="asset-confirm__body" aria-busy={checking || busy}>
        <output className="asset-confirm__notice" aria-live="polite">
          {props.notice ?? ""}
        </output>
        {checking ? (
          <output className="asset-confirm__checking" aria-live="polite">
            Checking who this affects…
          </output>
        ) : props.ended ? null : (
          <>
            <ul className="asset-confirm__lines">
              {lines.map((line) => (
                <li key={line}>{line}</li>
              ))}
            </ul>
            {artifacts.length > 0 ? (
              <div className="asset-confirm__affected">
                <h3 className="asset-confirm__label">Affected artifacts</h3>
                <ul>
                  {artifacts.slice(0, SHOWN_ARTIFACTS).map((a) => (
                    <li key={a.prismId}>
                      <span className="asset-confirm__title">{a.title || "Untitled"}</span>
                      <span className="asset-confirm__versions">{versionList(a.versions)}</span>
                    </li>
                  ))}
                  {more > 0 ? <li className="asset-confirm__more">and {more} more</li> : null}
                </ul>
              </div>
            ) : null}
          </>
        )}
        {props.error ? (
          <p className="asset-confirm__error" role="alert">
            {props.error}
          </p>
        ) : null}
        <div className="asset-confirm__foot">
          <Button variant="ghost" size="sm" onClick={props.onClose}>
            {props.ended ? "Close" : "Cancel"}
          </Button>
          {props.ended ? null : (
            <Button
              variant={props.danger ? "danger" : "primary"}
              size="sm"
              disabled={checking || busy}
              onClick={props.onConfirm}
            >
              {busy ? props.busyLabel : props.confirmLabel}
            </Button>
          )}
        </div>
      </div>
    </Modal>
  );
}

const ACTION_COPY: Record<
  ApprovalKind,
  { title: (label: string, project?: string) => string; confirm: string; busy: string }
> = {
  promote: {
    title: (label, project) => `Add “${label}” to ${project ? `“${project}”` : "the project"}?`,
    confirm: "Add to project",
    busy: "Adding…",
  },
  revoke: {
    title: (label) => `Revoke “${label}” everywhere?`,
    confirm: "Revoke everywhere",
    busy: "Revoking…",
  },
  remove: {
    title: (label, project) =>
      `Remove “${label}” from ${project ? `“${project}”` : "the project"}?`,
    confirm: "Remove from project",
    busy: "Removing…",
  },
};

/** The confirmation for a token-guarded action, driven by its flow's state. */
export function AssetApprovalDialog<R>({
  kind,
  flow,
  state,
  label,
  projectName,
}: {
  kind: ApprovalKind;
  flow: ApprovalFlow<R>;
  state: ApprovalState<R>;
  label: string;
  projectName?: string | undefined;
}) {
  const copy = ACTION_COPY[kind];
  const { phase, approval } = state;
  // Re-render once the token ages out, so the button says it will check again.
  const [, tick] = useState(0);
  useEffect(() => {
    if (phase !== "review" || !approval) return;
    const left = Date.parse(approval.expiresAt) - Date.now();
    if (!Number.isFinite(left) || left <= 0) return;
    const t = setTimeout(() => tick((n) => n + 1), Math.min(left + 50, 2 ** 31 - 1));
    return () => clearTimeout(t);
  }, [phase, approval]);
  const stale = phase === "review" && flow.expired();
  return (
    <AssetConfirmDialog
      open={phase !== "idle" && phase !== "done"}
      title={copy.title(label, projectName)}
      lines={approval ? approvalLines(kind, approval, projectName) : []}
      artifacts={approval?.artifacts ?? []}
      artifactCount={approval?.artifactCount ?? 0}
      checking={phase === "checking"}
      busy={phase === "confirming"}
      ended={phase === "failed"}
      notice={
        stale
          ? "This confirmation expired. Check again to see the current impact."
          : state.notice
            ? NOTICE_COPY[state.notice]
            : null
      }
      error={state.error}
      confirmLabel={stale ? "Check again" : copy.confirm}
      busyLabel={copy.busy}
      danger={kind !== "promote"}
      onConfirm={() => void flow.confirm()}
      onClose={flow.cancel}
    />
  );
}
