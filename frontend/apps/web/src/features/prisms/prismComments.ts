// Pure helpers for Prism collaborative & AI-fix comments: anchor parsing, threading, and
// structured AI debug/fix prompts (single comment or batch + console diagnostics).

import type { PrismCommentDto, PrismKind } from "@rantai/api-client";

export type CommentAnchorKind = "element" | "text" | "code_line" | "general";

export interface CommentAnchor {
  xPct?: number | undefined;
  yPct?: number | undefined;
  selector?: string | undefined;
  tagName?: string | undefined;
  quotedText?: string | undefined;
  lineStart?: number | undefined;
  lineEnd?: number | undefined;
  codeSnippet?: string | undefined;
}

export interface PendingAnchor {
  kind: CommentAnchorKind;
  anchor: CommentAnchor;
}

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

/** Builds structured review/debug instructions for AI from 1 or N comments + console errors. */
export function buildCommentsFixPayload(
  title: string,
  kind: PrismKind,
  version: number,
  threads: readonly CommentThread[],
  consoleErrors: readonly string[] = [],
): string {
  const lines: string[] = [`Review comments on ${kind} artifact "${title}" (v${version}):`, ""];
  threads.forEach((t, idx) => {
    const c = t.root;
    const a = readAnchor(c.anchor);
    const parts: string[] = [];
    if (c.anchorKind === "code_line" && a.lineStart !== undefined) {
      parts.push(
        a.lineEnd && a.lineEnd !== a.lineStart
          ? `lines ${a.lineStart}-${a.lineEnd}`
          : `line ${a.lineStart}`,
      );
      if (a.codeSnippet) parts.push(`code: \`${a.codeSnippet.slice(0, 120)}\``);
    } else if (c.anchorKind === "element" || c.anchorKind === "text") {
      if (a.selector) parts.push(`selector: ${a.selector}`);
      if (a.quotedText) parts.push(`text: "${a.quotedText.slice(0, 140)}"`);
    }
    // Lines and selectors moved since: the model has to find the place by its text.
    if (c.version !== version) parts.push(`made on v${c.version}, its place may have moved`);
    const target = parts.length > 0 ? ` [${parts.join(" | ")}]` : "";
    lines.push(`${idx + 1}. (${c.authorLabel}${target}): ${c.body}`);
    for (const r of t.replies) {
      lines.push(`   - Reply (${r.authorLabel}): ${r.body}`);
    }
  });
  if (consoleErrors.length > 0) {
    lines.push(
      "",
      "Recent runtime console errors:",
      ...consoleErrors.slice(-5).map((e) => `- ${e}`),
    );
  }
  return lines.join("\n");
}
