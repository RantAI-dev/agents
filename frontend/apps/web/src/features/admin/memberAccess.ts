import type { WorkspaceFeaturesDto } from "@rantai/api-client";

export type MemberPageFlag =
  | "allowMemberAgentsPage"
  | "allowMemberToolsPage"
  | "allowMemberKnowledgePage"
  | "allowMemberPrismsPage";

export type MemberAccessFlags = Record<MemberPageFlag, boolean>;

/** `hybrid` is never picked directly: it is whatever mix the individual switches leave. */
export type MemberAccessMode = "chat-only" | "hybrid" | "self-serve";

export const MEMBER_ACCESS_PRESETS: Record<
  Exclude<MemberAccessMode, "hybrid">,
  MemberAccessFlags
> = {
  "chat-only": {
    allowMemberAgentsPage: false,
    allowMemberToolsPage: false,
    allowMemberKnowledgePage: false,
    allowMemberPrismsPage: true,
  },
  "self-serve": {
    allowMemberAgentsPage: true,
    allowMemberToolsPage: true,
    allowMemberKnowledgePage: true,
    allowMemberPrismsPage: true,
  },
};

export const MEMBER_ACCESS_MODE_LABEL: Record<MemberAccessMode, string> = {
  "chat-only": "Chat & Creations only",
  hybrid: "Hybrid",
  "self-serve": "Self-serve",
};

export const MEMBER_PAGE_ROWS: ReadonlyArray<{ key: MemberPageFlag; label: string; off: string }> =
  [
    {
      key: "allowMemberAgentsPage",
      label: "Agents & builder",
      off: "Off: members chat with published agents only.",
    },
    {
      key: "allowMemberToolsPage",
      label: "Tools & MCP",
      off: "Off: members use admin-configured tools only. Personal tools stop working.",
    },
    {
      key: "allowMemberKnowledgePage",
      label: "Knowledge",
      off: "Off: agents still retrieve; members can't manage KBs.",
    },
    {
      key: "allowMemberPrismsPage",
      label: "Creations",
      off: "Off: members can't open Prisms.",
    },
  ];

function matches(f: MemberAccessFlags, preset: MemberAccessFlags): boolean {
  return MEMBER_PAGE_ROWS.every(({ key }) => f[key] === preset[key]);
}

export function memberAccessMode(f: MemberAccessFlags): MemberAccessMode {
  if (matches(f, MEMBER_ACCESS_PRESETS["chat-only"])) return "chat-only";
  if (matches(f, MEMBER_ACCESS_PRESETS["self-serve"])) return "self-serve";
  return "hybrid";
}

/** Just the four page flags, so a preset PATCH never echoes server-computed fields back. */
export function memberFlags(f: WorkspaceFeaturesDto): MemberAccessFlags {
  return {
    allowMemberAgentsPage: f.allowMemberAgentsPage,
    allowMemberToolsPage: f.allowMemberToolsPage,
    allowMemberKnowledgePage: f.allowMemberKnowledgePage,
    allowMemberPrismsPage: f.allowMemberPrismsPage,
  };
}

/**
 * The single PATCH body a preset click sends: all four flags at once, so members never see a
 * half-applied mode. `null` for "hybrid" (not pickable) or when the preset is already in force.
 */
export function presetPatch(
  target: MemberAccessMode,
  current: MemberAccessFlags,
): MemberAccessFlags | null {
  if (target === "hybrid" || memberAccessMode(current) === target) return null;
  return { ...MEMBER_ACCESS_PRESETS[target] };
}
