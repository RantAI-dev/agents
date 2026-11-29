import { useEffect, useRef, useState } from "react";
import {
  type FileUploader,
  MAX_ATTACH_FILES,
  type StagedFile,
  discardUpload,
  readAttachment,
  rejectReason,
  revokePreview,
  stageFile,
  uploadStaged,
} from "./attachments";

export interface StagedFilesOptions {
  /** Uploads at once when present; without it only text files are read and inlined. */
  api?: FileUploader | undefined;
  incognito: boolean;
  /** Files already staged elsewhere (the composer's, when the modal opens). */
  initial?: readonly StagedFile[];
}

export interface StagedSnapshot {
  files: StagedFile[];
  errors: string[];
}

export interface StagedStore {
  get: () => StagedSnapshot;
  add: (list: FileList | readonly File[] | null) => void;
  remove: (id: string) => void;
  /** Drops every file: server copies of files staged here are deleted, thumbnails revoked. */
  clear: () => void;
  /** Hands every file on (to a sent turn, or modal → composer) and empties the list. */
  release: (options?: { revokePreviews?: boolean }) => StagedFile[];
  /** Takes `next` as the staged set; files it leaves out are dropped like `remove`. */
  replace: (next: readonly StagedFile[]) => void;
  setErrors: (errors: string[]) => void;
  /** The surface closed: files staged here and never handed on are deleted. */
  dispose: () => void;
  /** Follows the surface's current API and Incognito flag for uploads started from now on. */
  sync: (options: Pick<StagedFilesOptions, "api" | "incognito">) => void;
}

/**
 * Staged attachments for one turn, independent of React. Uploads run concurrently and land by
 * local id, so a file removed (or a surface closed) mid-upload is deleted on the server as soon
 * as its upload returns. Files passed in as `initial` stay their owner's until handed back.
 */
export function createStagedStore(
  options: StagedFilesOptions,
  onChange: (snapshot: StagedSnapshot) => void = () => undefined,
): StagedStore {
  let api = options.api;
  let incognito = options.incognito;
  let files = [...(options.initial ?? [])];
  let errors: string[] = [];
  // Ids still wanted; an upload that resolves for an id outside this set is an orphan.
  const alive = new Set(files.map((f) => f.id));
  let inherited = new Set(files.map((f) => f.id));

  const emit = () => onChange({ files, errors });
  const set = (next: StagedFile[], nextErrors = errors) => {
    files = next;
    errors = nextErrors;
    emit();
  };
  const drop = (f: StagedFile) => {
    alive.delete(f.id);
    inherited.delete(f.id);
    discardUpload(api, f);
    revokePreview(f);
  };
  const land = (next: StagedFile) => {
    if (!alive.has(next.id)) {
      discardUpload(api, next);
      revokePreview(next);
      return;
    }
    set(files.map((f) => (f.id === next.id ? next : f)));
  };

  return {
    get: () => ({ files, errors }),
    sync: (next) => {
      api = next.api;
      incognito = next.incognito;
    },
    add: (list) => {
      if (!list || list.length === 0) return;
      const online = api !== undefined;
      const next = [...files];
      const problems: string[] = [];
      for (const file of Array.from(list)) {
        const reason = rejectReason(file, online);
        if (reason) {
          problems.push(reason);
          continue;
        }
        // Same name replaces the earlier file, so re-dropping an edited file does not double it.
        const at = next.findIndex((f) => f.name === file.name);
        if (at < 0 && next.length >= MAX_ATTACH_FILES) {
          problems.push(`Up to ${MAX_ATTACH_FILES} files per message; ${file.name} was skipped.`);
          continue;
        }
        const staged = stageFile(file, file);
        alive.add(staged.id);
        const old = next[at];
        if (old) {
          if (!inherited.has(old.id)) drop(old);
          next[at] = staged;
        } else next.push(staged);
        if (api) void uploadStaged(api, staged, file, incognito).then(land);
        else
          void readAttachment(file).then((r) =>
            land(
              r.ok
                ? { ...staged, status: "ready", text: r.attachment.text }
                : { ...staged, status: "error", error: r.error },
            ),
          );
      }
      set(next, problems);
    },
    remove: (id) => {
      const f = files.find((x) => x.id === id);
      // A file passed in as `initial` still belongs to its owner until this surface hands back.
      if (f && !inherited.has(f.id)) drop(f);
      else alive.delete(id);
      set(files.filter((x) => x.id !== id));
    },
    clear: () => {
      for (const f of files) {
        if (!inherited.has(f.id)) drop(f);
        else alive.delete(f.id);
      }
      set([], []);
    },
    release: ({ revokePreviews = false } = {}) => {
      const out = files;
      for (const f of out) {
        alive.delete(f.id);
        inherited.delete(f.id);
        if (revokePreviews) revokePreview(f);
      }
      set([], []);
      return out;
    },
    replace: (list) => {
      const next = [...list];
      const keep = new Set(next.map((f) => f.id));
      for (const f of files) if (!keep.has(f.id)) drop(f);
      for (const f of next) alive.add(f.id);
      inherited = new Set();
      set(next);
    },
    setErrors: (next) => set(files, next),
    dispose: () => {
      for (const f of files) if (!inherited.has(f.id)) drop(f);
      alive.clear();
    },
  };
}

export interface StagedFiles extends Omit<StagedStore, "get" | "dispose" | "sync"> {
  files: StagedFile[];
  errors: string[];
  uploading: boolean;
}

/** `createStagedStore` bound to a component: renders on change, disposes on unmount. */
export function useStagedFiles(options: StagedFilesOptions): StagedFiles {
  const [snapshot, setSnapshot] = useState<StagedSnapshot>(() => ({
    files: [...(options.initial ?? [])],
    errors: [],
  }));
  const optionsRef = useRef(options);
  optionsRef.current = options;
  const storeRef = useRef<StagedStore | null>(null);
  if (!storeRef.current) storeRef.current = createStagedStore(options, setSnapshot);
  storeRef.current.sync(options);

  useEffect(() => {
    // StrictMode re-runs effects; a store disposed by the first cleanup must not be reused.
    if (!storeRef.current) storeRef.current = createStagedStore(optionsRef.current, setSnapshot);
    const live = storeRef.current;
    return () => {
      live.dispose();
      storeRef.current = null;
    };
  }, []);

  return {
    files: snapshot.files,
    errors: snapshot.errors,
    uploading: snapshot.files.some((f) => f.status === "uploading"),
    add: (list) => storeRef.current?.add(list),
    remove: (id) => storeRef.current?.remove(id),
    clear: () => storeRef.current?.clear(),
    release: (opts) => storeRef.current?.release(opts) ?? [],
    replace: (next) => storeRef.current?.replace(next),
    setErrors: (next) => storeRef.current?.setErrors(next),
  };
}
