// Plain words for asset facts: origins, sizes, uses and what a confirmation will change.

import type { AssetApproval, AssetDto, AssetUse } from "@rantai/api-client";

export const USE_OPTIONS: readonly { value: AssetUse; label: string }[] = [
  { value: "place", label: "Use in artifact" },
  { value: "reference_only", label: "Reference only" },
];

const ORIGINS: Record<string, string> = {
  chat: "This chat",
  project: "Project",
  generated: "Generated",
};

export function originLabel(origin: string): string {
  return ORIGINS[origin] ?? "Uploaded";
}

export function roleLabel(role: string): string {
  return role ? role.charAt(0).toUpperCase() + role.slice(1).replace(/_/g, " ") : "";
}

export function dimensions(width?: number | null, height?: number | null): string {
  return width && height ? `${width} × ${height}` : "";
}

/** `Logo · 640 × 160`, or why the asset can't be picked yet. */
export function assetMeta(asset: Pick<AssetDto, "role" | "status" | "width" | "height">): string {
  if (asset.status === "pending") return "Processing…";
  if (asset.status === "failed") return "Couldn’t be processed";
  return [roleLabel(asset.role), dimensions(asset.width, asset.height)].filter(Boolean).join(" · ");
}

export function assetUseLabel(use: AssetUse): string {
  return USE_OPTIONS.find((o) => o.value === use)?.label ?? "";
}

/** A picked asset's starting use: what the chat last recorded, else placement. */
export function defaultUse(asset: Pick<AssetDto, "allowedUse">): AssetUse {
  return asset.allowedUse === "reference_only" ? "reference_only" : "place";
}

function plural(n: number, one: string, many = `${one}s`): string {
  return `${n} ${n === 1 ? one : many}`;
}

/** Where a saved version puts an image, when the server recorded a name for the spot. */
export function placementLabel(placement: unknown): string | null {
  if (typeof placement !== "object" || placement === null) return null;
  const p = placement as Record<string, unknown>;
  for (const key of ["label", "slot", "name", "target"]) {
    const v = p[key];
    if (typeof v === "string" && v.trim()) return v.trim();
  }
  return null;
}

export type ApprovalKind = "promote" | "revoke" | "remove";

/** What the person is about to allow, one fact per line, in the order they matter. */
export function approvalLines(
  kind: ApprovalKind,
  approval: AssetApproval,
  projectName?: string,
): string[] {
  if (kind === "promote") {
    const where = projectName ? `“${projectName}”` : "this project";
    const grants = approval.projectGrants ?? approval.projects[0]?.grantCount ?? 0;
    return [
      `Everyone with access to ${where} can see this image and use it in their work.`,
      grants > 0
        ? `The project is shared with ${plural(grants, "person or group", "people or groups")}.`
        : "Right now only the project owner has access.",
      "The project keeps its own copy, even if this chat is deleted.",
    ];
  }
  const lines = [
    kind === "remove"
      ? "It stops loading from this project right away and is queued for deletion."
      : "It stops loading everywhere right away and is queued for deletion.",
  ];
  const artifacts = approval.artifactCount;
  const pins = approval.versionPins ?? 0;
  lines.push(
    artifacts > 0
      ? `${plural(artifacts, "artifact")} (${plural(pins, "saved version")}) will show it as unavailable.`
      : "No saved artifact uses it.",
  );
  const chats = approval.chatBindings ?? 0;
  const projects = approval.projectBindings ?? 0;
  if (chats + projects > 0) {
    const where = [
      chats > 0 ? plural(chats, "chat") : null,
      projects > 0 ? plural(projects, "project") : null,
    ].filter(Boolean);
    lines.push(`It disappears from ${where.join(" and ")}.`);
  }
  lines.push("Copies people already downloaded can’t be recalled.");
  return lines;
}

export function versionList(versions: readonly number[]): string {
  return versions.map((v) => `v${v}`).join(", ");
}

export const NOTICE_COPY = {
  expired: "That confirmation expired, so we checked again. Review and confirm.",
  changed: "Something changed since you opened this. Review the new impact and confirm again.",
} as const;
