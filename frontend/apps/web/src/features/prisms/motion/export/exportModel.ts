// MP4 export of one saved version (spec §7): the job's words, its progress and what failed.

import type { MotionExportDto, MotionExportProfile } from "@rantai/api-client";

export const PROFILES: readonly { value: MotionExportProfile; label: string; hint: string }[] = [
  { value: "proof720", label: "720p proof", hint: "Quick to render, for review." },
  { value: "delivery1080", label: "1080p", hint: "Full size, for publishing." },
];

const ACTIVE = new Set(["queued", "running"]);
export const isActive = (job: Pick<MotionExportDto, "status"> | null) =>
  job !== null && ACTIVE.has(job.status);

export const STEPS = ["queued", "preparing", "rendering", "encoding", "verifying"] as const;
export const STEP_LABELS: Record<(typeof STEPS)[number], string> = {
  queued: "Waiting to start",
  preparing: "Preparing",
  rendering: "Rendering frames",
  encoding: "Encoding MP4",
  verifying: "Checking the file",
};

/** Where an active job is: "queued" until a worker takes it, then its stage. */
export function stepOf(job: MotionExportDto): (typeof STEPS)[number] {
  if (job.status === "queued") return "queued";
  const stage = job.stage as (typeof STEPS)[number] | null;
  return stage && STEPS.includes(stage) ? stage : "preparing";
}

/** Rendered frames as a whole percent; frames are the only progress the server reports. */
export function percentOf(job: MotionExportDto): number {
  if (job.frameCount <= 0) return 0;
  return Math.min(100, Math.floor((job.completedFrames / job.frameCount) * 100));
}

export function profileLabel(profile: string): string {
  return PROFILES.find((p) => p.value === profile)?.label ?? profile;
}

export function sizeLabel(bytes: number | null | undefined): string {
  if (!bytes || bytes <= 0) return "";
  if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function durationLabel(ms: number | null | undefined): string {
  if (!ms || ms <= 0) return "";
  return `${(ms / 1000).toFixed(1)} s`;
}

/** "until 24 Dec, 08:30" in the viewer's zone; null when the server gave no expiry. */
export function expiryLabel(expiresAt: string | null | undefined, locale?: string): string | null {
  if (!expiresAt) return null;
  const at = new Date(expiresAt);
  if (Number.isNaN(at.getTime())) return null;
  const when = new Intl.DateTimeFormat(locale, {
    day: "numeric",
    month: "short",
    hour: "2-digit",
    minute: "2-digit",
  }).format(at);
  return `until ${when}`;
}

export const isExpired = (job: MotionExportDto, now: number) =>
  job.expiresAt !== null && job.expiresAt !== undefined && Date.parse(job.expiresAt) <= now;

/** What a failed job says, by its envelope code; the job reason is shown beside it. */
export const FAILURE_COPY: Record<string, string> = {
  sandbox_unavailable: "Unavailable, try later. Rendering is switched off right now.",
  timeout: "The render took too long and was stopped.",
  motion_invalid: "This version can't be rendered.",
  unavailable: "Unavailable, try later.",
  not_found: "Something the film uses is no longer available.",
  conflict: "The version changed while it was rendering.",
  internal: "The file couldn't be made on our side.",
};

export function failureOf(job: MotionExportDto): { text: string; reason: string | null } {
  const code = job.error?.code ?? "internal";
  const details = job.error?.details as { code?: unknown } | null | undefined;
  const reason = typeof details?.code === "string" ? details.code : null;
  return { text: FAILURE_COPY[code] ?? FAILURE_COPY.internal ?? "", reason };
}
