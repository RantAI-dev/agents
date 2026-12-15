// Pure helpers for Prism collaborative & AI-fix comments: anchor parsing, threading, and
// structured AI debug/fix prompts (single comment or batch + console diagnostics).

import type { PrismCommentDto, PrismKind } from "@rantai/api-client";
import { locate } from "./commentSpots";

export type CommentAnchorKind = "element" | "text" | "code_line" | "general";

export interface CommentAnchor {
  xPct?: number | undefined;
  yPct?: number | undefined;
  selector?: string | undefined;
  tagName?: string | undefined;
  quotedText?: string | undefined;
  /** The opening tag as the page has it. */
  openTag?: string | undefined;
  /** Which one it is of the `of` elements with the same opening tag and text. */
  nth?: number | undefined;
  of?: number | undefined;
  lineStart?: number | undefined;
  lineEnd?: number | undefined;
  codeSnippet?: string | undefined;
}

export interface PendingAnchor {
  kind: CommentAnchorKind;
  anchor: CommentAnchor;
  /** The version it was picked on; the comment is posted on that one, whatever is shown later. */
  version?: number;
}

/** At most this many comments go to the AI at once, so each still gets its attention. */
export const FIX_BATCH = 8;

export interface CommentThread {
  root: PrismCommentDto;
  replies: PrismCommentDto[];
}

function asStr(v: unknown): string | undefined {
  return typeof v === "string" && v.trim() ? v.trim() : undefined;
}

function asNum(v: unknown): number | undefined {
  return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}

export function readAnchor(raw: unknown): CommentAnchor {
  if (!raw || typeof raw !== "object") return {};
  const o = raw as Record<string, unknown>;
  return {
    xPct: asNum(o.xPct),
    yPct: asNum(o.yPct),
    selector: asStr(o.selector),
    tagName: asStr(o.tagName),
    quotedText: asStr(o.quotedText),
    openTag: asStr(o.openTag),
    nth: asNum(o.nth),
    of: asNum(o.of),
    lineStart: asNum(o.lineStart),
    lineEnd: asNum(o.lineEnd),
    codeSnippet: asStr(o.codeSnippet),
  };
}

export function anchorSummary(kind: string, raw: unknown): string | null {
  const a = readAnchor(raw);
  if (kind === "code_line" && a.lineStart !== undefined) {
    const range =
      a.lineEnd && a.lineEnd !== a.lineStart
        ? `Lines ${a.lineStart}–${a.lineEnd}`
        : `Line ${a.lineStart}`;
    return a.codeSnippet ? `${range}: ${a.codeSnippet.slice(0, 48)}` : range;
  }
  if (kind === "element" || kind === "text") {
    if (a.quotedText) return `"${a.quotedText.slice(0, 56)}"`;
    if (a.selector) return a.selector.slice(0, 56);
    if (a.tagName) return `<${a.tagName}>`;
  }
  return null;
}

export function groupCommentThreads(comments: readonly PrismCommentDto[]): CommentThread[] {
  const byParent = new Map<string, PrismCommentDto[]>();
  const roots: PrismCommentDto[] = [];
  for (const c of comments) {
    if (c.parentId) {
      const list = byParent.get(c.parentId) ?? [];
      list.push(c);
      byParent.set(c.parentId, list);
    } else {
      roots.push(c);
    }
  }
  return roots.map((root) => ({ root, replies: byParent.get(root.id) ?? [] }));
}

export function commentedLineCounts(comments: readonly PrismCommentDto[]): Map<number, number> {
  const map = new Map<number, number>();
  for (const c of comments) {
    if (c.parentId || c.status !== "open" || c.anchorKind !== "code_line") continue;
    const { lineStart } = readAnchor(c.anchor);
    if (lineStart !== undefined) map.set(lineStart, (map.get(lineStart) ?? 0) + 1);
  }
  return map;
}

export interface PreviewPin {
  commentId: string;
  index: number;
  xPct: number;
  yPct: number;
  author: string;
  body: string;
}

export function previewPinsForVersion(
  comments: readonly PrismCommentDto[],
  version: number,
): PreviewPin[] {
  const pins: PreviewPin[] = [];
  for (const c of comments) {
    if (c.parentId || c.status !== "open" || c.version !== version) continue;
    if (c.anchorKind !== "element" && c.anchorKind !== "text") continue;
    const a = readAnchor(c.anchor);
    if (a.xPct === undefined || a.yPct === undefined) continue;
    pins.push({
      commentId: c.id,
      index: pins.length + 1,
      xPct: a.xPct,
      yPct: a.yPct,
      author: c.authorLabel,
      body: c.body,
    });
  }
  return pins;
}

/** Where a comment points, as the AI can find it in the source it is about to edit. */
function targetOf(c: PrismCommentDto, kind: PrismKind, version: number, source: string): string {
  const sameVersion = c.version === version;
  if (c.anchorKind === "general") {
    return sameVersion ? "the whole document" : `the whole document | made on v${c.version}`;
  }
  const a = readAnchor(c.anchor);
  const parts: string[] = [];
  const line = c.anchorKind === "code_line" ? a.lineStart : undefined;
  if (line !== undefined && sameVersion) {
    parts.push(a.lineEnd && a.lineEnd !== line ? `lines ${line}-${a.lineEnd}` : `line ${line}`);
    if (a.codeSnippet) parts.push(`code: \`${a.codeSnippet.slice(0, 120)}\``);
    return parts.join(" | ");
  }
  if (a.selector) parts.push(`selector: ${a.selector}`);
  if (a.quotedText) parts.push(`text: "${a.quotedText.slice(0, 140)}"`);
  if (a.codeSnippet) parts.push(`code: \`${a.codeSnippet.slice(0, 120)}\``);
  if (sameVersion && a.nth && a.of && a.of > 1) {
    parts.push(`number ${a.nth} of ${a.of} that look the same`);
  }
  const spot = locate(kind, source, a, sameVersion);
  if (spot.type === "found") parts.push(`source line ${spot.line}: \`${spot.excerpt}\``);
  if (spot.type === "unclear") parts.push(`could be source lines ${spot.lines.join(", ")}`);
  if (spot.type === "missing" && !sameVersion) parts.push("not found in this version");
  if (!sameVersion) parts.push(`made on v${c.version}`);
  return parts.join(" | ");
}

/**
 * A comment made on another version whose place cannot be found for sure in this one. The AI would
 * be guessing, so it waits for a person to pin it again or resolve it.
 */
export function needsReview(
  c: PrismCommentDto,
  kind: PrismKind,
  version: number,
  source: string,
): boolean {
  if (c.anchorKind === "general" || c.version === version) return false;
  return locate(kind, source, readAnchor(c.anchor), false).type !== "found";
}

export interface CommentsFixSelection {
  placeable: CommentThread[];
  skipped: CommentThread[];
  payload: string | null;
}

/**
 * Re-checks each comment thread against `version`'s `source`, drops any that cannot be placed
 * unambiguously, and builds the AI fix payload for the remaining ones (or `null` if none fit).
 */
export function prepareCommentsFixForVersion(
  title: string,
  kind: PrismKind,
  version: number,
  source: string,
  threads: readonly CommentThread[],
  consoleErrors: readonly string[] = [],
): CommentsFixSelection {
  const placeable: CommentThread[] = [];
  const skipped: CommentThread[] = [];
  for (const thread of threads) {
    if (needsReview(thread.root, kind, version, source)) skipped.push(thread);
    else placeable.push(thread);
  }
  if (placeable.length === 0) return { placeable, skipped, payload: null };
  return {
    placeable,
    skipped,
    payload: buildCommentsFixPayload(title, kind, version, source, placeable, consoleErrors),
  };
}

/** Builds structured review/debug instructions for AI from 1 or N comments + console errors. */
export function buildCommentsFixPayload(
  title: string,
  kind: PrismKind,
  version: number,
  source: string,
  threads: readonly CommentThread[],
  consoleErrors: readonly string[] = [],
): string {
  const lines: string[] = [`Review comments on ${kind} artifact "${title}" (v${version}):`, ""];
  threads.forEach(({ root, replies }, idx) => {
    const target = targetOf(root, kind, version, source);
    lines.push(`${idx + 1}. (${root.authorLabel}${target ? ` [${target}]` : ""}): ${root.body}`);
    for (const r of replies) lines.push(`   - Reply (${r.authorLabel}): ${r.body}`);
  });
  if (consoleErrors.length > 0) {
    lines.push(
      "",
      "Recent runtime console errors:",
      ...consoleErrors.slice(-5).map((e) => `- ${e}`),
    );
  }
  lines.push(
    "",
    "Change only the place each comment points to, not others that look like it. If several places fit and nothing above tells them apart, change none of them and say which places fit. If its place is gone, leave that comment out.",
  );
  return lines.join("\n");
}
