import type { ProjectDetailDto, ProjectDto } from "@rantai/api-client";

/** Server limit for base64 project file uploads (10 MiB raw). */
export const MAX_PROJECT_FILE_BYTES = 10 * 1024 * 1024;

export type ProjectAccessRole = "view" | "edit" | "admin";

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function formatShortDate(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "";
  return date.toLocaleDateString("en-US", { month: "short", day: "numeric" });
}

export function visibilityLabel(project: Pick<ProjectDto, "visibility">): string {
  switch (project.visibility) {
    case "workspace":
      return "Workspace";
    case "shared":
      return "Shared";
    default:
      return "Private";
  }
}

export function projectContextSummary(
  project: Pick<ProjectDetailDto, "fileCount" | "kbCount">,
): string {
  const parts: string[] = [];
  if (project.fileCount > 0) {
    parts.push(`${project.fileCount} ${project.fileCount === 1 ? "file" : "files"}`);
  }
  if (project.kbCount > 0) {
    parts.push(`${project.kbCount} ${project.kbCount === 1 ? "KB" : "KBs"}`);
  }
  return parts.join(" · ");
}

export function roleLabel(level: string): string {
  switch (level) {
    case "admin":
      return "Admin";
    case "edit":
      return "Can edit";
    default:
      return "Can view";
  }
}

export function initialFrom(label: string): string {
  const clean = label.trim();
  return clean ? (clean[0] ?? "?").toUpperCase() : "?";
}

export async function fileToBase64(file: File): Promise<string> {
  const buffer = await file.arrayBuffer();
  const bytes = new Uint8Array(buffer);
  let binary = "";
  const chunkSize = 0x8000;
  for (let i = 0; i < bytes.length; i += chunkSize) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunkSize));
  }
  return btoa(binary);
}
