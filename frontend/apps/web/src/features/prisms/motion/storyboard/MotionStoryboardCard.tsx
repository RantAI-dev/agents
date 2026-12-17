import type { ChatAttachmentDto, MotionStoryboardDto, RantaiApi } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import { useEffect, useId, useState, useSyncExternalStore } from "react";
import { CanvasGlyph } from "../../canvasGlyphs";
import { timers } from "../motionReview";
import { PAUSED_COPY, useMotionSwitches } from "../switches";
import { StoryboardEditor } from "./StoryboardEditor";
import "./storyboard.css";
import { FAILURE_COPY, STATE_COPY, fileLabel, seconds, totalFrames } from "./storyboardModel";
import {
  type StoryboardDeps,
  type StoryboardProblem,
  type StoryboardStore,
  type StoryboardView,
  createStoryboardStore,
} from "./storyboardStore";

export interface MotionStoryboardCardProps {
  api: StoryboardDeps["api"] & Pick<RantaiApi, "getMe">;
  chatId: string;
  messageId: string;
  ordinal: number;
  /** Files of this chat: what shots may reference and what a reference may be replaced with. */
  files: readonly ChatAttachmentDto[];
  onOpenPrism: (prismId: string, version: number) => void;
}

function useStoryboard(props: MotionStoryboardCardProps, announce: (m: string) => void) {
  const [held] = useState(() => {
    const latest = { props, announce };
    const store = createStoryboardStore(() => ({
      api: latest.props.api,
      chatId: latest.props.chatId,
      messageId: latest.props.messageId,
      ordinal: latest.props.ordinal,
      schedule: timers,
      announce: latest.announce,
      openPrism: latest.props.onOpenPrism,
    }));
    return { latest, store };
  });
  held.latest.props = props;
  held.latest.announce = announce;
  const { store } = held;
  useEffect(() => {
    void store.reload();
    return store.attach();
  }, [store]);
  return {
    store,
    view: useSyncExternalStore(store.subscribe, store.getSnapshot, store.getSnapshot),
  };
}

/** The storyboard a turn proposed, in the chat: check it, change it, then build the draft. */
export function MotionStoryboardCard(props: MotionStoryboardCardProps) {
  useMotionSwitches(props.api);
  const [said, setSaid] = useState("");
  const { store, view } = useStoryboard(props, setSaid);
  return (
    <StoryboardCardView
      view={view}
      store={store}
      files={props.files}
      said={said}
      onOpenPrism={props.onOpenPrism}
    />
  );
}

export function StoryboardCardView({
  view,
  store,
  files,
  said = "",
  onOpenPrism,
}: {
  view: StoryboardView;
  store: StoryboardStore;
  files: readonly ChatAttachmentDto[];
  said?: string;
  onOpenPrism: (prismId: string, version: number) => void;
}) {
  const titleId = useId();
  const { board, load } = view;
  if (load !== "ready" || !board) {
    return (
      <section className="sb sb--quiet" aria-label="Storyboard">
        <StoryboardPlaceholder load={load} onRetry={() => void store.reload()} />
      </section>
    );
  }
  const shots = view.edit?.shots ?? board.shots;
  return (
    <section className="sb" aria-labelledby={titleId} aria-busy={board.state === "building"}>
      <header className="sb__head">
        <span className="sb__tile" aria-hidden="true">
          <CanvasGlyph name="film" size={18} />
        </span>
        <div className="sb__heading">
          <h3 className="sb__title" id={titleId}>
            {view.edit?.title || board.title}
          </h3>
          <p className="sb__meta">
            {shots.length === 1 ? "1 shot" : `${shots.length} shots`} ·{" "}
            {seconds(totalFrames(shots))} · {audioSummary(board)}
          </p>
        </div>
        <span className={`sb__state sb__state--${board.state}`}>
          {board.state === "ready" && board.version
            ? `v${board.version}`
            : (STATE_COPY[board.state] ?? board.state)}
        </span>
      </header>

      {view.edit ? (
        <StoryboardEditor view={view} store={store} files={files} />
      ) : (
        <StoryboardShots board={board} files={files} />
      )}

      <ProblemNote problem={view.problem} store={store} />
      {board.state === "failed" && !view.edit ? <BuildFailure board={board} /> : null}
      <StoryboardActions view={view} store={store} board={board} onOpenPrism={onOpenPrism} />
      <output className="sr-only" aria-live="polite">
        {said}
      </output>
    </section>
  );
}

function audioSummary(board: MotionStoryboardDto) {
  return board.audio.choice === "licensed" ? "Licensed audio" : "No audio";
}

function StoryboardPlaceholder({ load, onRetry }: { load: string; onRetry: () => void }) {
  if (load === "loading") {
    return <output className="sb__quiet">Loading the storyboard…</output>;
  }
  if (load === "missing") {
    return (
      <p className="sb__quiet">
        This storyboard wasn't saved, so it can't be built. Ask for it again.
      </p>
    );
  }
  return (
    <p className="sb__quiet" role="alert">
      Couldn't load the storyboard.{" "}
      <button type="button" className="sb__link" onClick={onRetry}>
        Retry
      </button>
    </p>
  );
}

function StoryboardShots({
  board,
  files,
}: {
  board: MotionStoryboardDto;
  files: readonly ChatAttachmentDto[];
}) {
  return (
    <>
      <ol className="sb__shots">
        {board.shots.map((shot, i) => (
          <li key={shot.id} className="sb-shot">
            <span className="sb-shot__n" aria-hidden="true">
              {i + 1}
            </span>
            <div className="sb-shot__body">
              <p className="sb-shot__copy">
                <span className="sr-only">{`Shot ${i + 1}: `}</span>
                {shot.copy}
              </p>
              <p className="sb-shot__meta">
                <span className="rai-mono">{seconds(shot.durationFrames)}</span>
                {shot.assetRefs.map((ref) => (
                  <span key={ref} className="sb-file">
                    {fileLabel(files, ref)}
                  </span>
                ))}
              </p>
              {shot.notes ? <p className="sb-shot__notes">{shot.notes}</p> : null}
            </div>
          </li>
        ))}
      </ol>
      <dl className="sb__facts">
        <div>
          <dt>Audio</dt>
          <dd>
            {board.audio.choice === "licensed"
              ? `${board.audio.title ?? fileLabel(files, board.audio.fileId ?? "")} · ${board.audio.license ?? ""}`
              : "None"}
          </dd>
        </div>
        {board.assumptions.length > 0 ? (
          <div>
            <dt>Assumptions</dt>
            <dd>
              <ul className="sb__assumptions">
                {board.assumptions.map((a) => (
                  <li key={a}>{a}</li>
                ))}
              </ul>
            </dd>
          </div>
        ) : null}
      </dl>
    </>
  );
}

function BuildFailure({ board }: { board: MotionStoryboardDto }) {
  const code = board.errorCode ?? "internal";
  return (
    <div className="sb__problem" role="alert">
      <p>
        <b>The draft couldn't be built.</b> {FAILURE_COPY[code] ?? "Nothing was saved."} Edit the
        storyboard or try again.
      </p>
      <p className="sb__code rai-mono">{code}</p>
      {board.diagnostics.length > 0 ? (
        <details className="sb__details">
          <summary>Details</summary>
          <ul>
            {board.diagnostics.map((d) => (
              <li key={d}>{d}</li>
            ))}
          </ul>
        </details>
      ) : null}
    </div>
  );
}

const PROBLEM_COPY: Record<StoryboardProblem["kind"], string> = {
  conflict: "This storyboard was changed elsewhere. Your edits are still here.",
  locked: "This storyboard is already being built, so it can't change now.",
  invalid: "Fix the marked fields, then save.",
  denied: "You can't change this storyboard.",
  offline: "Couldn't reach the server. Your edits are kept; try again.",
  paused: `${PAUSED_COPY.authoring} The storyboard and your edits are kept.`,
};

function ProblemNote({
  problem,
  store,
}: {
  problem: StoryboardProblem | null;
  store: StoryboardStore;
}) {
  if (!problem) return null;
  return (
    <div className="sb__problem" role="alert">
      <p>{PROBLEM_COPY[problem.kind]}</p>
      {problem.kind === "conflict" ? (
        <div className="sb__choices">
          <button type="button" className="sb__link" onClick={store.takeLatest}>
            Use the saved version
          </button>
          {problem.latest ? (
            <button type="button" className="sb__link" onClick={() => void store.keepMine()}>
              Save mine over it
            </button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

function StoryboardActions({
  view,
  store,
  board,
  onOpenPrism,
}: {
  view: StoryboardView;
  store: StoryboardStore;
  board: MotionStoryboardDto;
  onOpenPrism: (prismId: string, version: number) => void;
}) {
  const paused = !useMotionSwitches().authoring;
  const reasonId = useId();
  const reason = paused ? (
    <output className="sb__wait" id={reasonId}>
      {PAUSED_COPY.authoring}
    </output>
  ) : null;
  const draftLock = paused ? { "aria-describedby": reasonId } : {};
  if (board.state === "building") {
    return (
      <footer className="sb__foot">
        <span className="sb__pulse" aria-hidden="true" />
        <output className="sb__wait">Building the draft. It opens here when it's ready.</output>
      </footer>
    );
  }
  if (board.state === "ready") {
    return (
      <footer className="sb__foot">
        <span className="sb__wait">Built from this storyboard.</span>
        <span className="sb__grow" />
        {board.prismId ? (
          <Button
            variant="primary"
            size="sm"
            onClick={() => onOpenPrism(board.prismId ?? "", board.version ?? 1)}
          >
            Open v{board.version ?? 1}
          </Button>
        ) : null}
      </footer>
    );
  }
  const busy = view.busy !== null;
  if (view.edit) {
    return (
      <footer className="sb__foot">
        {reason}
        <span className="sb__grow" />
        <Button variant="ghost" size="sm" disabled={busy} onClick={store.cancelEdit}>
          Cancel
        </Button>
        <Button variant="secondary" size="sm" disabled={busy} onClick={() => void store.save()}>
          {view.busy === "saving" ? "Saving…" : "Save"}
        </Button>
        <Button
          variant="primary"
          size="sm"
          disabled={busy || paused}
          {...draftLock}
          onClick={() => void store.createDraft()}
        >
          Create draft
        </Button>
      </footer>
    );
  }
  return (
    <footer className="sb__foot">
      {reason}
      <span className="sb__grow" />
      <Button
        variant="ghost"
        size="sm"
        disabled={busy}
        icon={<CanvasGlyph name="pencil" size={13} />}
        onClick={store.startEdit}
      >
        Edit
      </Button>
      <Button
        variant="primary"
        size="sm"
        disabled={busy || paused}
        {...draftLock}
        onClick={() => void store.createDraft()}
      >
        {view.busy === "drafting"
          ? "Starting…"
          : board.state === "failed"
            ? "Try again"
            : "Create draft"}
      </Button>
    </footer>
  );
}
