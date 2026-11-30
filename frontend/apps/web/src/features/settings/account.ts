// Account pane: the caller's profile (`/v1/me`) and their signed-in sessions.

import type { MeProfileDto, UpdateMeRequest, UserSessionDto } from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";

export interface ProfileDraft {
  displayName: string;
  nickname: string;
  workType: string;
}

export function profileDraft(me: MeProfileDto): ProfileDraft {
  return { displayName: me.displayName, nickname: me.nickname, workType: me.workType };
}

/** Only changed fields; a blank display name is never sent (the server rejects it). */
export function profilePatch(saved: ProfileDraft, draft: ProfileDraft): UpdateMeRequest {
  const patch: UpdateMeRequest = {};
  const name = draft.displayName.trim();
  if (name && name !== saved.displayName) patch.displayName = name;
  if (draft.nickname.trim() !== saved.nickname) patch.nickname = draft.nickname.trim();
  if (draft.workType.trim() !== saved.workType) patch.workType = draft.workType.trim();
  return patch;
}

export async function saveProfile(
  api: RantaiApi,
  saved: ProfileDraft,
  draft: ProfileDraft,
): Promise<MeProfileDto | null> {
  const patch = profilePatch(saved, draft);
  if (Object.keys(patch).length === 0) return null;
  return api.updateMe(patch);
}

export async function loadSessions(api: RantaiApi): Promise<UserSessionDto[]> {
  const { data } = await api.listMySessions();
  // This device first, then most recently active.
  return [...data].sort(
    (a, b) => Number(b.isCurrent) - Number(a.isCurrent) || b.updatedAt.localeCompare(a.updatedAt),
  );
}

export async function signOutSession(
  api: RantaiApi,
  list: readonly UserSessionDto[],
  id: string,
): Promise<UserSessionDto[]> {
  await api.revokeMySession(id);
  return list.filter((s) => s.id !== id);
}

export async function signOutOtherSessions(
  api: RantaiApi,
  list: readonly UserSessionDto[],
): Promise<{ sessions: UserSessionDto[]; revokedCount: number }> {
  const res = await api.revokeOtherMySessions();
  return {
    sessions: list.filter((s) => s.isCurrent),
    revokedCount: res.revokedCount,
  };
}

const CLIENT_LABEL: Record<string, string> = {
  web: "Web browser",
  mobile: "Mobile app",
  desktop: "Desktop app",
  cli: "Command line",
};

export function sessionDevice(s: UserSessionDto): string {
  return s.deviceLabel || CLIENT_LABEL[s.clientKind] || s.clientKind || "Unknown device";
}

export function lastActive(s: UserSessionDto, now = Date.now()): string {
  if (s.isCurrent) return "Active now";
  const t = Date.parse(s.updatedAt);
  if (Number.isNaN(t)) return "—";
  const minutes = Math.round((now - t) / 60_000);
  if (minutes < 2) return "Just now";
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours} h ago`;
  return new Date(t).toLocaleDateString();
}
