import type { ChatAttachmentDto } from "@rantai/api-client";
import { Icon, Segmented } from "@rantai/ui";
import { useState } from "react";
import { CanvasGlyph } from "../../canvasGlyphs";
import {
  MAX_COPY,
  MAX_NOTES,
  type StoryboardEdit,
  fileLabel,
  framesOf,
  moveShot,
  patchShot,
  replaceAsset,
  seconds,
  totalFrames,
} from "./storyboardModel";
import type { StoryboardStore, StoryboardView } from "./storyboardStore";

type Audio = "none" | "licensed";

/** Field error text under an input, tied to it by id so screen readers hear it. */
function FieldError({ id, text }: { id: string; text: string | undefined }) {
  return text ? (
    <span className="sb-field__err" id={id}>
      {text}
    </span>
  ) : null;
}

/** The creator's edit of a storyboard: every change stays local until Save or Create draft. */
export function StoryboardEditor({
  view,
  store,
  files,
}: {
  view: StoryboardView;
  store: StoryboardStore;
  files: readonly ChatAttachmentDto[];
}) {
  const edit = view.edit as StoryboardEdit;
  const err = view.problems;
  // The typed seconds, so "4." can be on its way to "4.5" without snapping back.
  const [typed, setTyped] = useState<Record<string, string>>({});
  const change = (next: StoryboardEdit) => store.change(next);
  const total = totalFrames(edit.shots);
  const last = edit.shots.length - 1;

  return (
    <div className="sb-edit">
      <label className="sb-field">
        <span className="sb-field__label">Title</span>
        <input
          className="sb-input"
          value={edit.title}
          maxLength={200}
          aria-invalid={Boolean(err["/title"])}
          aria-describedby={err["/title"] ? "sb-err-title" : undefined}
          onChange={(e) => change({ ...edit, title: e.target.value })}
        />
        <FieldError id="sb-err-title" text={err["/title"]} />
      </label>

      <ol className="sb__shots sb__shots--edit">
        {edit.shots.map((shot, i) => {
          const n = i + 1;
          const base = `/shots/${i}`;
          return (
            <li key={shot.id} className="sb-shot sb-shot--edit">
              <div className="sb-shot__bar">
                <span className="sb-shot__n" aria-hidden="true">
                  {n}
                </span>
                <span className="sb-shot__name">Shot {n}</span>
                <span className="sb__grow" />
                <button
                  type="button"
                  className="sb-icon"
                  aria-label={`Move shot ${n} up`}
                  disabled={i === 0}
                  onClick={() => change(moveShot(edit, i, -1))}
                >
                  <CanvasGlyph name="chevron-up" size={14} />
                </button>
                <button
                  type="button"
                  className="sb-icon"
                  aria-label={`Move shot ${n} down`}
                  disabled={i === last}
                  onClick={() => change(moveShot(edit, i, 1))}
                >
                  <span className="sb-flip">
                    <CanvasGlyph name="chevron-up" size={14} />
                  </span>
                </button>
              </div>
              <label className="sb-field">
                <span className="sb-field__label">Copy</span>
                <textarea
                  className="sb-input sb-input--area"
                  rows={2}
                  maxLength={MAX_COPY}
                  value={shot.copy}
                  aria-label={`Shot ${n} copy`}
                  aria-invalid={Boolean(err[`${base}/copy`])}
                  aria-describedby={err[`${base}/copy`] ? `sb-err-${shot.id}-copy` : undefined}
                  onChange={(e) => change(patchShot(edit, i, { copy: e.target.value }))}
                />
                <FieldError id={`sb-err-${shot.id}-copy`} text={err[`${base}/copy`]} />
              </label>
              <div className="sb-row">
                <label className="sb-field sb-field--short">
                  <span className="sb-field__label">Length (s)</span>
                  <input
                    className="sb-input"
                    type="number"
                    inputMode="decimal"
                    min={0.1}
                    step={0.1}
                    value={typed[shot.id] ?? (shot.durationFrames / 30).toFixed(1)}
                    aria-label={`Shot ${n} length in seconds`}
                    aria-invalid={Boolean(err[`${base}/durationFrames`])}
                    aria-describedby={
                      err[`${base}/durationFrames`] ? `sb-err-${shot.id}-len` : undefined
                    }
                    onChange={(e) => {
                      setTyped((t) => ({ ...t, [shot.id]: e.target.value }));
                      change(patchShot(edit, i, { durationFrames: framesOf(e.target.value) }));
                    }}
                    onBlur={() => setTyped(({ [shot.id]: _drop, ...rest }) => rest)}
                  />
                  <FieldError id={`sb-err-${shot.id}-len`} text={err[`${base}/durationFrames`]} />
                </label>
                <AssetRefs
                  shotNumber={n}
                  refs={shot.assetRefs}
                  files={files}
                  errors={err}
                  base={base}
                  onReplace={(from, to) => change(replaceAsset(edit, i, from, to))}
                />
              </div>
              <label className="sb-field">
                <span className="sb-field__label">Notes</span>
                <textarea
                  className="sb-input sb-input--area"
                  rows={1}
                  maxLength={MAX_NOTES}
                  value={shot.notes}
                  aria-label={`Shot ${n} notes`}
                  onChange={(e) => change(patchShot(edit, i, { notes: e.target.value }))}
                />
              </label>
            </li>
          );
        })}
      </ol>
      <p className={err["/shots"] ? "sb-total sb-total--bad" : "sb-total"} id="sb-total">
        Total {seconds(total)}
        {err["/shots"] ? ` · ${err["/shots"]}` : " · 3 to 60 s"}
      </p>

      <AudioFields edit={edit} files={files} errors={err} onChange={change} />
      <Assumptions edit={edit} errors={err} onChange={change} />
    </div>
  );
}

function AssetRefs({
  shotNumber,
  refs,
  files,
  errors,
  base,
  onReplace,
}: {
  shotNumber: number;
  refs: readonly string[];
  files: readonly ChatAttachmentDto[];
  errors: Readonly<Record<string, string>>;
  base: string;
  onReplace: (from: string, to: string) => void;
}) {
  if (refs.length === 0) {
    return <p className="sb-field sb-field__hint">No files in this shot.</p>;
  }
  return (
    <div className="sb-field sb-refs">
      <span className="sb-field__label">Files</span>
      {refs.map((ref, r) => {
        const name = fileLabel(files, ref);
        const error = errors[`${base}/assetRefs/${r}`];
        return (
          <label key={ref} className="sb-ref">
            <span className="sr-only">{`Replace ${name} in shot ${shotNumber}`}</span>
            <select
              className="sb-input sb-select"
              value={ref}
              aria-invalid={Boolean(error)}
              onChange={(e) => onReplace(ref, e.target.value)}
            >
              {files.some((f) => f.id === ref) ? null : <option value={ref}>{name}</option>}
              {files.map((f) => (
                <option key={f.id} value={f.id}>
                  {f.filename}
                </option>
              ))}
            </select>
            {error ? <span className="sb-field__err">{error}</span> : null}
          </label>
        );
      })}
    </div>
  );
}

function AudioFields({
  edit,
  files,
  errors,
  onChange,
}: {
  edit: StoryboardEdit;
  files: readonly ChatAttachmentDto[];
  errors: Readonly<Record<string, string>>;
  onChange: (next: StoryboardEdit) => void;
}) {
  const audio = edit.audio;
  const set = (patch: Partial<StoryboardEdit["audio"]>) =>
    onChange({ ...edit, audio: { ...audio, ...patch } });
  return (
    <fieldset className="sb-group">
      <legend className="sb-field__label">Audio</legend>
      <Segmented<Audio>
        label="Audio"
        value={audio.choice === "licensed" ? "licensed" : "none"}
        options={[
          { value: "none", label: "No audio" },
          { value: "licensed", label: "Licensed track" },
        ]}
        onChange={(choice) => set({ choice })}
      />
      {audio.choice === "licensed" ? (
        <div className="sb-row sb-row--wrap">
          <label className="sb-field">
            <span className="sb-field__label">File</span>
            <select
              className="sb-input sb-select"
              value={audio.fileId ?? ""}
              aria-invalid={Boolean(errors["/audio/fileId"])}
              onChange={(e) => set({ fileId: e.target.value || null })}
            >
              <option value="">Choose a file of this chat</option>
              {files.map((f) => (
                <option key={f.id} value={f.id}>
                  {f.filename}
                </option>
              ))}
            </select>
            <FieldError id="sb-err-audio-file" text={errors["/audio/fileId"]} />
          </label>
          <label className="sb-field">
            <span className="sb-field__label">Track</span>
            <input
              className="sb-input"
              maxLength={200}
              value={audio.title ?? ""}
              aria-invalid={Boolean(errors["/audio/title"])}
              onChange={(e) => set({ title: e.target.value })}
            />
            <FieldError id="sb-err-audio-title" text={errors["/audio/title"]} />
          </label>
          <label className="sb-field">
            <span className="sb-field__label">Licence</span>
            <input
              className="sb-input"
              maxLength={200}
              value={audio.license ?? ""}
              aria-invalid={Boolean(errors["/audio/license"])}
              onChange={(e) => set({ license: e.target.value })}
            />
            <FieldError id="sb-err-audio-license" text={errors["/audio/license"]} />
          </label>
        </div>
      ) : null}
    </fieldset>
  );
}

function Assumptions({
  edit,
  errors,
  onChange,
}: {
  edit: StoryboardEdit;
  errors: Readonly<Record<string, string>>;
  onChange: (next: StoryboardEdit) => void;
}) {
  if (edit.assumptions.length === 0) return null;
  const set = (i: number, text: string | null) =>
    onChange({
      ...edit,
      assumptions:
        text === null
          ? edit.assumptions.filter((_, j) => j !== i)
          : edit.assumptions.map((a, j) => (j === i ? text : a)),
    });
  return (
    <fieldset className="sb-group">
      <legend className="sb-field__label">Assumptions</legend>
      {edit.assumptions.map((a, i) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: assumptions are plain strings without ids
        <div key={i} className="sb-row">
          <input
            className="sb-input"
            maxLength={500}
            value={a}
            aria-label={`Assumption ${i + 1}`}
            aria-invalid={Boolean(errors[`/assumptions/${i}`])}
            onChange={(e) => set(i, e.target.value)}
          />
          <button
            type="button"
            className="sb-icon"
            aria-label={`Remove assumption ${i + 1}`}
            onClick={() => set(i, null)}
          >
            <Icon name="x" size={13} />
          </button>
        </div>
      ))}
    </fieldset>
  );
}
