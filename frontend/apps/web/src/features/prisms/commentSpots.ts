// Where in the source the element or line of a comment is, so the AI edits that place only.

import type { PrismKind } from "@rantai/api-client";
import type { CommentAnchor } from "./prismComments";

export type SourceSpot =
  | { type: "found"; line: number; excerpt: string }
  /** Several places fit and nothing tells them apart. */
  | { type: "unclear"; lines: number[] }
  | { type: "missing" };

const EXCERPT = 160;
const MAX_LINES = 8;

function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** Offsets of texts that follow each other; the page folds white space, the source may not. */
function hitsOf(source: string, ...texts: readonly (string | undefined)[]): number[] {
  const parts = texts.map((text) => (text ?? "").trim());
  if (parts.some((part) => !part)) return [];
  const pattern = parts
    .map((part) => part.split(/\s+/).map(escapeRegExp).join("\\s+"))
    .join("\\s*");
  return [...source.matchAll(new RegExp(pattern, "g"))].map((m) => m.index);
}

function lineAt(source: string, offset: number): number {
  return source.slice(0, offset).split("\n").length;
}

function excerptAt(source: string, offset: number): string {
  const start = source.lastIndexOf("\n", offset - 1) + 1;
  const end = source.indexOf("\n", offset);
  const line = source.slice(start, end < 0 ? undefined : end);
  // A minified document is one line; show the part around the place.
  const from = line.length > EXCERPT ? Math.max(0, offset - start - 40) : 0;
  return line.slice(from, from + EXCERPT).trim();
}

/** The opening tag as the source would have it. React writes `className`, and props the page lacks. */
function tagNeedle(kind: PrismKind, openTag: string | undefined): string {
  if (!openTag) return "";
  if (kind !== "react") return openTag;
  const classes = /\sclass="([^"]+)"/.exec(openTag)?.[1];
  return classes ? `className="${classes}"` : "";
}

/**
 * `sameVersion` is false for a comment on another version: then its position among equal elements
 * says nothing, and only a place that exists once counts. Even that is not trusted when the
 * element had look-alikes (one may have been removed, leaving the wrong one unique) or when only
 * its bare tag matched.
 */
export function locate(
  kind: PrismKind,
  source: string,
  anchor: CommentAnchor,
  sameVersion: boolean,
): SourceSpot {
  const found = (offset: number): SourceSpot => ({
    type: "found",
    line: lineAt(source, offset),
    excerpt: excerptAt(source, offset),
  });
  let unclear: number[] = [];
  const tag = tagNeedle(kind, anchor.openTag);
  const hadTwins = (anchor.of ?? 1) > 1;
  const tiers = [
    hitsOf(source, anchor.codeSnippet),
    hitsOf(source, anchor.openTag, anchor.quotedText),
    hitsOf(source, anchor.quotedText),
    hitsOf(source, tag),
  ];
  for (const [tier, hits] of tiers.entries()) {
    const [only] = hits;
    const weak = !sameVersion && (hadTwins || tier === tiers.length - 1);
    if (hits.length === 1 && only !== undefined && !weak) return found(only);
    const nth = anchor.nth ?? 0;
    const same = hits[nth - 1];
    if (sameVersion && same !== undefined && hits.length === anchor.of) return found(same);
    if (hits.length > 0 && (unclear.length === 0 || hits.length < unclear.length)) unclear = hits;
  }
  if (unclear.length === 0) return { type: "missing" };
  const lines = [...new Set(unclear.map((offset) => lineAt(source, offset)))];
  return { type: "unclear", lines: lines.slice(0, MAX_LINES) };
}
