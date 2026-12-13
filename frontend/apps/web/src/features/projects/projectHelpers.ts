import {
  ApiRequestError,
  type ProjectDetailDto,
  type ProjectDto,
  type RantaiApi,
} from "@rantai/api-client";
import { DOCUMENT_EXTENSIONS, INLINE_EXTENSIONS } from "../workspace/attachments";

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

/** No images: a project gives the model text only, and the server refuses a file without any. */
export const PROJECT_FILE_ACCEPT = [...DOCUMENT_EXTENSIONS, ...INLINE_EXTENSIONS].join(",");

function refusal(err: ApiRequestError): string {
  if (err.status === 413) return "Larger than 10 MB.";
  return err.fieldErrors.length > 0 ? err.detail : "This file type is not supported.";
}

/**
 * Uploads files one after another and returns `name: why` for each one that was not added. A file
 * the server refuses does not stop the rest; anything else (no connection, no access any more)
 * would hit every file and is thrown.
 */
export async function uploadProjectFiles(
  api: Pick<RantaiApi, "uploadProjectFile">,
  projectId: string,
  files: readonly File[],
): Promise<string[]> {
  const refused: string[] = [];
  for (const file of files) {
    const filename = file.webkitRelativePath || file.name;
    if (file.size === 0 || file.size > MAX_PROJECT_FILE_BYTES) {
      refused.push(`${filename}: ${file.size === 0 ? "The file is empty." : "Larger than 10 MB."}`);
      continue;
    }
    try {
      await api.uploadProjectFile(projectId, { filename, dataBase64: await fileToBase64(file) });
    } catch (err) {
      if (!(err instanceof ApiRequestError) || (err.status !== 400 && err.status !== 413))
        throw err;
      refused.push(`${filename}: ${refusal(err)}`);
    }
  }
  return refused;
}

const REFUSALS_SHOWN = 5;

/** The refused files as lines; a folder of photos must not fill the dialog. */
export function refusedLines(refused: readonly string[]): string[] {
  const more = refused.length - REFUSALS_SHOWN;
  return more > 0 ? [...refused.slice(0, REFUSALS_SHOWN), `And ${more} more.`] : [...refused];
}
