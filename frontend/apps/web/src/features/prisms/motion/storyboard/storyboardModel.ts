// The storyboard a chat turn proposes before a film is built (spec §3): what it holds, the
// creator's edits to it and the same limits the server enforces, so a bad edit is caught here.

import type {
  ChatAttachmentDto,
  MotionStoryboardAudio,
  MotionStoryboardDto,
  MotionStoryboardShot,
} from "@rantai/api-client";

export const FPS = 30;
export const MAX_SHOTS = 24;
export const MAX_COPY = 2000;
export const MAX_NOTES = 1000;
export const MAX_ASSUMPTION = 500;
export const MIN_FRAMES = 90;
export const MAX_FRAMES = 1800;

/** Same rule as the server: a Motion artifact is a storyboard when it lists shots and no scenes. */
export function isStoryboardBody(body: string): boolean {
  try {
    const value: unknown = JSON.parse(body);
    return (
      typeof value === "object" &&
      value !== null &&
      !Array.isArray(value) &&
      "shots" in value &&
      !("scenes" in value)
    );
  } catch {
    return false;
  }
}

export interface StoryboardEdit {
  title: string;
  shots: MotionStoryboardShot[];
  audio: MotionStoryboardAudio;
  assumptions: string[];
}

export function editOf(board: MotionStoryboardDto): StoryboardEdit {
  return {
    title: board.title,
    shots: board.shots.map((s) => ({ ...s, assetRefs: [...s.assetRefs] })),
    audio: { ...board.audio },
    assumptions: [...board.assumptions],
  };
}

export function sameEdit(a: StoryboardEdit, b: StoryboardEdit): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

export const totalFrames = (shots: readonly MotionStoryboardShot[]) =>
  shots.reduce((sum, s) => sum + (s.durationFrames > 0 ? s.durationFrames : 0), 0);

/** "4.0 s": durations are whole frames, shown in seconds to one decimal. */
export const seconds = (frames: number) => `${(frames / FPS).toFixed(1)} s`;

/** A typed seconds value as whole frames; NaN when it isn't a number. */
export const framesOf = (secondsText: string) => {
  const value = Number(secondsText);
  return Number.isFinite(value) && secondsText.trim() !== "" ? Math.round(value * FPS) : Number.NaN;
};

/** Field problems keyed by the server's JSON Pointer, so local and server errors share one map. */
export type FieldProblems = Readonly<Record<string, string>>;

export function checkEdit(edit: StoryboardEdit): FieldProblems {
  const out: Record<string, string> = {};
  const title = edit.title.trim();
  if (!title || title.length > 200) out["/title"] = "Add a title of up to 200 characters.";
  if (edit.shots.length === 0 || edit.shots.length > MAX_SHOTS) {
    out["/shots"] = `Keep 1 to ${MAX_SHOTS} shots.`;
  }
  edit.shots.forEach((shot, i) => {
    if (!shot.copy.trim()) out[`/shots/${i}/copy`] = "Add the copy for this shot.";
    else if ([...shot.copy].length > MAX_COPY) out[`/shots/${i}/copy`] = "Copy is too long.";
    if (!Number.isInteger(shot.durationFrames) || shot.durationFrames <= 0) {
      out[`/shots/${i}/durationFrames`] = "Use a length above 0 s.";
    }
    if ([...shot.notes].length > MAX_NOTES) out[`/shots/${i}/notes`] = "Notes are too long.";
  });
  const total = totalFrames(edit.shots);
  if (edit.shots.length > 0 && !out["/shots"] && (total < MIN_FRAMES || total > MAX_FRAMES)) {
    out["/shots"] = `The film must run ${seconds(MIN_FRAMES)} to ${seconds(MAX_FRAMES)}.`;
  }
  if (edit.audio.choice === "licensed") {
    if (!edit.audio.fileId) out["/audio/fileId"] = "Choose the audio file.";
    if (!edit.audio.title?.trim()) out["/audio/title"] = "Name the track.";
    if (!edit.audio.license?.trim()) out["/audio/license"] = "Say how it is licensed.";
  }
  edit.assumptions.forEach((a, i) => {
    if (!a.trim() || [...a].length > MAX_ASSUMPTION) {
      out[`/assumptions/${i}`] = "Write the assumption, or remove it.";
    }
  });
  return out;
}

/** What goes on the wire: trimmed text, and audio fields only for a licensed choice. */
export function wireEdit(edit: StoryboardEdit): StoryboardEdit {
  const licensed = edit.audio.choice === "licensed";
  return {
    title: edit.title.trim(),
    shots: edit.shots.map((s) => ({ ...s, copy: s.copy.trim(), notes: s.notes.trim() })),
    audio: licensed
      ? {
          choice: "licensed",
          fileId: edit.audio.fileId ?? null,
          title: edit.audio.title?.trim() ?? null,
          license: edit.audio.license?.trim() ?? null,
        }
      : { choice: "none", fileId: null, title: null, license: null },
    assumptions: edit.assumptions.map((a) => a.trim()),
  };
}

export function moveShot(edit: StoryboardEdit, index: number, delta: -1 | 1): StoryboardEdit {
  const to = index + delta;
  if (to < 0 || to >= edit.shots.length) return edit;
  const shots = [...edit.shots];
  const [moved] = shots.splice(index, 1);
  if (moved) shots.splice(to, 0, moved);
  return { ...edit, shots };
}

export function patchShot(
  edit: StoryboardEdit,
  index: number,
  patch: Partial<Pick<MotionStoryboardShot, "copy" | "notes" | "durationFrames">>,
): StoryboardEdit {
  return { ...edit, shots: edit.shots.map((s, i) => (i === index ? { ...s, ...patch } : s)) };
}

/** Swaps one referenced file for another of the chat's; the reference keeps its place. */
export function replaceAsset(
  edit: StoryboardEdit,
  index: number,
  from: string,
  to: string,
): StoryboardEdit {
  return {
    ...edit,
    shots: edit.shots.map((s, i) =>
      i === index
        ? { ...s, assetRefs: [...new Set(s.assetRefs.map((ref) => (ref === from ? to : ref)))] }
        : s,
    ),
  };
}

/** A file the chat holds, by id; a reference the chat doesn't hold still shows, as unknown. */
export function fileLabel(files: readonly ChatAttachmentDto[], id: string): string {
  return files.find((f) => f.id === id)?.filename ?? "File not in this chat";
}

/** Distinct files of a chat, newest last, as offered for replacement. */
export function chatFiles(lists: readonly (readonly ChatAttachmentDto[] | undefined)[]) {
  const seen = new Map<string, ChatAttachmentDto>();
  for (const list of lists) for (const f of list ?? []) seen.set(f.id, f);
  return [...seen.values()];
}

export const STATE_COPY: Record<string, string> = {
  draft: "Storyboard",
  building: "Building the draft…",
  ready: "Draft ready",
  failed: "Draft failed",
};

/** Why the build failed, in words; the code itself is shown beside it. */
export const FAILURE_COPY: Record<string, string> = {
  motion_invalid: "The generated scene didn't pass the Motion checks.",
  timeout: "Building took too long.",
  unavailable: "The model isn't available right now.",
  rate_limited: "Too many builds at once.",
  not_found: "A file the storyboard uses is no longer available.",
  internal: "Something went wrong on our side.",
};
