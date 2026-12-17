import type { ChatAttachmentDto } from "@rantai/api-client";
import { Button, SelectMenu } from "@rantai/ui";
import { useRef } from "react";
import type { UploadableFile } from "../../../workspace/attachments";
import { AUDIO_ACCEPT, AUDIO_RULE, type AudioView } from "./audioStore";
import { sizeLabel } from "./exportModel";

/** The menu entry that pages in older files instead of picking one. */
const MORE = "__more__";

export interface ExportAudioProps {
  audio: AudioView;
  /** The picked file; null is "No audio", the default. */
  value: string | null;
  /** The picked file's name, for when its page is not listed. */
  valueName: string | null;
  onChange: (fileId: string | null, name: string | null) => void;
  onUpload: (file: UploadableFile) => void;
  onRetry: () => void;
  onMore: () => void;
}

/** The optional audio bed of an MP4 export: one of the caller's audio uploads, or none. */
export function ExportAudio({
  audio,
  value,
  valueName,
  onChange,
  onUpload,
  onRetry,
  onMore,
}: ExportAudioProps) {
  const inputRef = useRef<HTMLInputElement>(null);
  const loading = audio.status === "idle" || audio.status === "loading";
  const listed = value === null || audio.files.some((f) => f.id === value);
  const options = [
    { value: "", label: "No audio" },
    ...audio.files.map((f: ChatAttachmentDto) => ({
      value: f.id,
      label: f.filename,
      hint: sizeLabel(f.byteSize),
    })),
    ...(audio.nextCursor
      ? [{ value: MORE, label: audio.loadingMore ? "Loading…" : "Show older files" }]
      : []),
  ];
  if (!listed && value) options.splice(1, 0, { value, label: valueName ?? "Picked file" });
  return (
    <div className="mx__field">
      <span className="mx__label" aria-hidden="true">
        Audio
      </span>
      <div className="mx__row">
        <SelectMenu
          ariaLabel="Audio"
          className="mx__audio"
          value={value ?? ""}
          options={options}
          disabled={loading}
          display={loading ? "Loading audio…" : undefined}
          onChange={(next) => {
            if (next === MORE) onMore();
            else onChange(next || null, options.find((o) => o.value === next)?.label ?? null);
          }}
        />
        <Button
          variant="ghost"
          size="sm"
          disabled={audio.uploading !== null}
          onClick={() => inputRef.current?.click()}
        >
          {audio.uploading ? "Uploading…" : "Upload audio"}
        </Button>
        <input
          ref={inputRef}
          type="file"
          accept={AUDIO_ACCEPT}
          className="sr-only"
          tabIndex={-1}
          aria-label="Upload audio"
          onChange={(event) => {
            const file = event.target.files?.[0];
            if (file) onUpload(file);
            event.target.value = "";
          }}
        />
      </div>
      {audio.status === "error" ? (
        <div className="mx__row">
          <p className="mx__hint">Couldn't load your audio files.</p>
          <Button variant="ghost" size="sm" onClick={onRetry}>
            Retry
          </Button>
        </div>
      ) : audio.status === "ready" && audio.files.length === 0 && !audio.refusal ? (
        <p className="mx__hint">No audio uploaded yet. {AUDIO_RULE}</p>
      ) : null}
      {audio.refusal ? (
        <p className="mx__problem" role="alert">
          {audio.refusal}
        </p>
      ) : null}
    </div>
  );
}
