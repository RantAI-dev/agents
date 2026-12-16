import type { MotionExportDto, MotionExportProfile, RantaiApi } from "@rantai/api-client";
import { Button, Segmented } from "@rantai/ui";
import { useEffect, useId, useState, useSyncExternalStore } from "react";
import { downloadBlob } from "../../canvasFiles";
import { CanvasGlyph } from "../../canvasGlyphs";
import { browserStore } from "../composer";
import { timers } from "../motionReview";
import "./motionExport.css";
import {
  PROFILES,
  STEPS,
  STEP_LABELS,
  durationLabel,
  expiryLabel,
  failureOf,
  isActive,
  isExpired,
  percentOf,
  profileLabel,
  sizeLabel,
  stepOf,
} from "./exportModel";
import {
  type ExportProblem,
  type ExportStore,
  type ExportView,
  exportStoreFor,
} from "./exportStore";

export interface AudioOption {
  id: string;
  label: string;
}

export interface MotionExportPanelProps {
  api: RantaiApi;
  prismId: string;
  /** The saved version on screen: the one a new export renders. */
  version: number;
  /** Licensed audio the person may lay under the film; the control hides without any. */
  audioOptions?: readonly AudioOption[] | undefined;
}

const storage = browserStore();

function useMotionExport(api: RantaiApi, prismId: string, announce: (m: string) => void) {
  const store = exportStoreFor({
    api,
    prismId,
    schedule: timers,
    storage,
    save: (blob, filename) => downloadBlob(filename, blob),
    visible: () => typeof document === "undefined" || document.visibilityState !== "hidden",
    now: () => Date.now(),
    announce,
  });
  useEffect(() => store.attach(), [store]);
  return {
    store,
    view: useSyncExternalStore(store.subscribe, store.getSnapshot, store.getSnapshot),
  };
}

/** Export of a saved version as MP4, in the Share menu's Export tab. */
export function MotionExportPanel({ api, prismId, version, audioOptions }: MotionExportPanelProps) {
  const [said, setSaid] = useState("");
  const { store, view } = useMotionExport(api, prismId, setSaid);
  return (
    <MotionExportView
      view={view}
      store={store}
      version={version}
      audioOptions={audioOptions ?? []}
      said={said}
      now={Date.now()}
    />
  );
}

export function MotionExportView({
  view,
  store,
  version,
  audioOptions,
  said = "",
  now,
}: {
  view: ExportView;
  store: ExportStore;
  version: number;
  audioOptions: readonly AudioOption[];
  said?: string;
  now: number;
}) {
  const titleId = useId();
  const { job } = view;
  return (
    <section className="mx" aria-labelledby={titleId}>
      <div className="mx__head">
        <span className="mx__badge" aria-hidden="true">
          MP4
        </span>
        <div>
          <h3 className="mx__title" id={titleId}>
            Video
          </h3>
          <p className="mx__lede">
            {job && job.version !== version
              ? `The last export is of v${job.version}.`
              : `Renders v${version} as saved. Comments and pins are never in the video.`}
          </p>
        </div>
      </div>
      {isActive(job) && job ? (
        <Progress job={job} view={view} store={store} />
      ) : job?.status === "succeeded" ? (
        <Ready job={job} view={view} store={store} now={now} />
      ) : job?.status === "failed" || job?.status === "cancelled" ? (
        <Ended job={job} store={store} busy={view.busy !== null} />
      ) : (
        <Choose view={view} store={store} version={version} audioOptions={audioOptions} />
      )}
      <ProblemNote problem={view.problem} now={now} />
      <output className="sr-only" aria-live="polite">
        {said}
      </output>
    </section>
  );
}

function Choose({
  view,
  store,
  version,
  audioOptions,
}: {
  view: ExportView;
  store: ExportStore;
  version: number;
  audioOptions: readonly AudioOption[];
}) {
  const hint = PROFILES.find((p) => p.value === view.profile)?.hint;
  const blocked = view.problem?.kind === "quota";
  return (
    <div className="mx__body">
      <div className="mx__row">
        <Segmented<MotionExportProfile>
          label="Quality"
          value={view.profile}
          options={PROFILES.map(({ value, label }) => ({ value, label }))}
          onChange={store.setProfile}
        />
        <span className="mx__hint">{hint}</span>
      </div>
      {audioOptions.length > 0 ? (
        <label className="mx__field">
          <span className="mx__label">Audio</span>
          <select
            className="mx__select"
            value={view.audioFileId ?? ""}
            onChange={(e) => store.setAudio(e.target.value || null)}
          >
            <option value="">None</option>
            {audioOptions.map((a) => (
              <option key={a.id} value={a.id}>
                {a.label}
              </option>
            ))}
          </select>
        </label>
      ) : null}
      <div className="mx__acts">
        <Button
          variant="primary"
          size="sm"
          disabled={view.busy !== null || blocked}
          onClick={() => void store.start(version)}
        >
          {view.busy === "starting" ? "Starting…" : `Export v${version}`}
        </Button>
      </div>
    </div>
  );
}

function Progress({
  job,
  view,
  store,
}: {
  job: MotionExportDto;
  view: ExportView;
  store: ExportStore;
}) {
  const at = STEPS.indexOf(stepOf(job));
  const pct = percentOf(job);
  return (
    <div className="mx__body" aria-busy="true">
      <p className="mx__status">
        Exporting v{job.version} · {profileLabel(job.profile)}
        {job.hasAudio ? " · with audio" : ""}
      </p>
      <ol className="mx__steps" aria-label="Export steps">
        {STEPS.map((step, i) => (
          <li
            key={step}
            className={i < at ? "is-done" : undefined}
            aria-current={i === at ? "step" : undefined}
          >
            {STEP_LABELS[step]}
          </li>
        ))}
      </ol>
      <div className="mx__meter">
        <progress max={100} value={pct} aria-label="Rendered frames" />
        <span className="mx__count rai-mono">
          {job.completedFrames} / {job.frameCount} frames
        </span>
      </div>
      {job.attempts > 1 ? <p className="mx__hint">Attempt {job.attempts} of 3.</p> : null}
      <div className="mx__acts">
        <Button
          variant="ghost"
          size="sm"
          disabled={view.busy !== null}
          onClick={() => void store.cancel()}
        >
          {view.busy === "cancelling" ? "Cancelling…" : "Cancel export"}
        </Button>
      </div>
    </div>
  );
}

function Ready({
  job,
  view,
  store,
  now,
}: {
  job: MotionExportDto;
  view: ExportView;
  store: ExportStore;
  now: number;
}) {
  const expired = isExpired(job, now);
  const facts = [
    `v${job.version}`,
    profileLabel(job.profile),
    durationLabel(job.outputDurationMs),
    sizeLabel(job.outputBytes),
    job.hasAudio ? "with audio" : "silent",
  ].filter(Boolean);
  const until = expiryLabel(job.expiresAt);
  return (
    <div className="mx__body">
      <p className="mx__status">{expired ? "This MP4 expired" : "MP4 ready"}</p>
      <p className="mx__facts">{facts.join(" · ")}</p>
      {until && !expired ? <p className="mx__hint">Download it {until}.</p> : null}
      <div className="mx__acts">
        {expired ? null : (
          <Button
            variant="primary"
            size="sm"
            disabled={view.busy !== null}
            icon={<CanvasGlyph name="download" size={13} />}
            onClick={() => void store.download()}
          >
            {view.busy === "downloading" ? "Downloading…" : "Download MP4"}
          </Button>
        )}
        <Button variant={expired ? "primary" : "ghost"} size="sm" onClick={store.clear}>
          {expired ? "Export again" : "New export"}
        </Button>
      </div>
    </div>
  );
}

function Ended({
  job,
  store,
  busy,
}: {
  job: MotionExportDto;
  store: ExportStore;
  busy: boolean;
}) {
  if (job.status === "cancelled") {
    return (
      <div className="mx__body">
        <p className="mx__status">Export cancelled</p>
        <p className="mx__hint">Nothing was saved and nothing was charged.</p>
        <div className="mx__acts">
          <Button variant="secondary" size="sm" disabled={busy} onClick={store.clear}>
            New export
          </Button>
        </div>
      </div>
    );
  }
  const { text, reason } = failureOf(job);
  return (
    <div className="mx__body">
      <div className="mx__problem" role="alert">
        <p>
          <b>The MP4 of v{job.version} failed.</b> {text}
        </p>
        <p className="mx__hint">
          {reason ? <span className="rai-mono">{reason}</span> : null}
          {reason ? " · " : ""}
          {job.attempts === 1 ? "1 attempt" : `${job.attempts} attempts`}
        </p>
      </div>
      <div className="mx__acts">
        <Button variant="secondary" size="sm" disabled={busy} onClick={store.clear}>
          Start over
        </Button>
      </div>
    </div>
  );
}

function problemText(problem: ExportProblem, now: number): string {
  switch (problem.kind) {
    case "quota": {
      const s = Math.max(1, Math.ceil((problem.until - now) / 1000));
      return `Export limit reached: one export per person and two per workspace can run at once. Try again in ${s} s.`;
    }
    case "denied":
      return "You can't export this film.";
    case "expired":
      return "This file is no longer available. Export again.";
    case "busy":
      return "This export can't change now. It may have just finished.";
    case "invalid":
      return "This export can't be made from this version.";
    case "offline":
      return "Couldn't reach the server. Try again.";
  }
}

function ProblemNote({ problem, now }: { problem: ExportProblem | null; now: number }) {
  if (!problem) return null;
  return (
    <p className="mx__problem" role="alert">
      {problemText(problem, now)}
    </p>
  );
}
