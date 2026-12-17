import type { MotionExportDto } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import { type ReactNode, useId } from "react";
import { CanvasGlyph } from "../../canvasGlyphs";
import {
  durationLabel,
  expiryLabel,
  failureOf,
  isExpired,
  profileLabel,
  sizeLabel,
} from "./exportModel";
import type { ExportStore, ExportView } from "./exportStore";

/** The caller's recent finished exports, as the server lists them. */
export function ExportHistory({
  view,
  store,
  now,
}: {
  view: ExportView;
  store: ExportStore;
  now: number;
}) {
  const titleId = useId();
  let body: ReactNode;
  if (view.history === "idle" || view.history === "loading") {
    body = <output className="mx__hint">Loading recent exports…</output>;
  } else if (view.history === "error") {
    body = (
      <div className="mx__row">
        <p className="mx__hint">Couldn't load recent exports.</p>
        <Button variant="ghost" size="sm" onClick={() => void store.reloadHistory()}>
          Retry
        </Button>
      </div>
    );
  } else if (view.recent.length === 0) {
    // With a job on screen there is nothing to add; otherwise say the list is empty.
    body = view.job ? null : <p className="mx__hint">No finished exports yet.</p>;
  } else {
    body = (
      <ul className="mx__list" aria-labelledby={titleId}>
        {view.recent.map((job) => (
          <Row key={job.id} job={job} view={view} store={store} now={now} />
        ))}
      </ul>
    );
  }
  if (!body) return null;
  return (
    <div className="mx__body mx__history">
      <h4 className="mx__sub" id={titleId}>
        Recent
      </h4>
      {body}
    </div>
  );
}

function Row({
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
  const name = `v${job.version} · ${profileLabel(job.profile)}`;
  const failed = job.status === "failed";
  const expired = job.status === "succeeded" && isExpired(job, now);
  const detail = failed
    ? `Failed. ${failureOf(job).text}`
    : expired
      ? "Expired. Export again to get a new file."
      : [
          durationLabel(job.outputDurationMs),
          sizeLabel(job.outputBytes),
          job.hasAudio ? "with audio" : "silent",
          expiryLabel(job.expiresAt),
        ]
          .filter(Boolean)
          .join(" · ");
  return (
    <li className="mx__item">
      <span className="mx__itemText">
        <span className="mx__itemName">{name}</span>
        <span className={failed ? "mx__itemFail" : "mx__hint"}>{detail}</span>
      </span>
      {job.status === "succeeded" && !expired ? (
        <Button
          variant="ghost"
          size="sm"
          aria-label={`Download ${name} MP4`}
          disabled={view.downloading !== null}
          icon={<CanvasGlyph name="download" size={13} />}
          onClick={() => void store.download(job.id)}
        >
          {view.downloading === job.id ? "Downloading…" : "Download"}
        </Button>
      ) : null}
    </li>
  );
}
