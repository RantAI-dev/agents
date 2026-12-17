// The caller's audio uploads an MP4 export may lay under the film (spec §7). The server sniffs the
// bytes and refuses anything that is not WAV, MP3, AAC or M4A within 15 MiB and 60 s; this store
// lists what it accepted, uploads a new file and says plainly when it was refused.

import { ApiRequestError, type ChatAttachmentDto, type RantaiApi } from "@rantai/api-client";
import {
  MAX_ATTACH_BYTES,
  type UploadableFile,
  fileToBase64,
} from "../../../workspace/attachments";

type AudioApi = Pick<RantaiApi, "listFiles" | "uploadFile" | "deleteFile">;

export interface AudioView {
  status: "idle" | "loading" | "ready" | "error";
  /** Newest first, as the server lists them. */
  files: readonly ChatAttachmentDto[];
  nextCursor: string | null;
  loadingMore: boolean;
  /** The name of the file being uploaded. */
  uploading: string | null;
  /** Why the last upload was refused, in words for the person who chose the file. */
  refusal: string | null;
}

export interface AudioStore {
  getSnapshot: () => AudioView;
  subscribe: (listener: () => void) => () => void;
  load: () => Promise<void>;
  loadMore: () => Promise<void>;
  /** Uploads one file; resolves to the accepted audio, or null with `refusal` set. */
  upload: (file: UploadableFile) => Promise<ChatAttachmentDto | null>;
}

const PAGE = 20;
export const AUDIO_ACCEPT = ".wav,.mp3,.aac,.m4a,audio/wav,audio/mpeg,audio/aac,audio/mp4";
export const AUDIO_RULE = "WAV, MP3, AAC or M4A, up to 15 MB and 60 s.";

function refusalOf(name: string, err: unknown): string {
  if (!(err instanceof ApiRequestError)) return `${name} didn't upload. Try again.`;
  if (err.status === 400) {
    const said = err.fieldErrors.find((f) => f.message)?.message;
    return said ? `${name}: ${said}` : `${name} can't be used. Audio must be ${AUDIO_RULE}`;
  }
  return `${name} didn't upload. Try again.`;
}

export function createAudioStore(api: AudioApi): AudioStore {
  let view: AudioView = {
    status: "idle",
    files: [],
    nextCursor: null,
    loadingMore: false,
    uploading: null,
    refusal: null,
  };
  const listeners = new Set<() => void>();
  const set = (patch: Partial<AudioView>) => {
    view = { ...view, ...patch };
    for (const l of listeners) l();
  };

  return {
    getSnapshot: () => view,
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    load: async () => {
      if (view.status === "loading") return;
      set({ status: "loading" });
      try {
        const page = await api.listFiles({ kind: "audio", limit: PAGE });
        set({ status: "ready", files: page.data, nextCursor: page.nextCursor ?? null });
      } catch {
        set({ status: "error" });
      }
    },
    loadMore: async () => {
      const cursor = view.nextCursor;
      if (!cursor || view.loadingMore) return;
      set({ loadingMore: true });
      try {
        const page = await api.listFiles({ kind: "audio", limit: PAGE, cursor });
        const seen = new Set(view.files.map((f) => f.id));
        set({
          files: [...view.files, ...page.data.filter((f) => !seen.has(f.id))],
          nextCursor: page.nextCursor ?? null,
          loadingMore: false,
        });
      } catch {
        // The files already listed stay usable; the next try asks for the same page.
        set({ loadingMore: false });
      }
    },
    upload: async (file) => {
      if (view.uploading) return null;
      if (file.size === 0) {
        set({ refusal: `${file.name} is empty.` });
        return null;
      }
      if (file.size > MAX_ATTACH_BYTES) {
        // Refused here so a large file is not sent only to be turned away.
        set({ refusal: `${file.name} is over 15 MB. Audio must be ${AUDIO_RULE}` });
        return null;
      }
      set({ uploading: file.name, refusal: null });
      try {
        const uploaded = await api.uploadFile({
          filename: file.name,
          ...(file.type ? { mimeType: file.type } : {}),
          dataBase64: await fileToBase64(file),
        });
        if (uploaded.kind !== "audio") {
          // Accepted as some other kind of file: it is no audio bed, so it is not kept.
          void api.deleteFile(uploaded.id).catch(() => undefined);
          set({ uploading: null, refusal: `${file.name} isn't audio. Use ${AUDIO_RULE}` });
          return null;
        }
        set({
          uploading: null,
          status: "ready",
          files: [uploaded, ...view.files.filter((f) => f.id !== uploaded.id)],
        });
        return uploaded;
      } catch (err) {
        set({ uploading: null, refusal: refusalOf(file.name, err) });
        return null;
      }
    },
  };
}
