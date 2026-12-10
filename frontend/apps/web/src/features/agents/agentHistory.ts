// Pure rules behind the History tab: what a published version looked like, how it differs from
// the live version or the editor's draft, and a line diff of its instructions.
import { normalizeModelId } from "../workspace/data";

import type { AgentVersionDto } from "@rantai/api-client";
import type { AgentDraft } from "./agentDraft";
import type { DraftChange } from "./buildRequest";

/** The settings a version snapshot and an editor draft have in common. */
export type ConfigSnapshot = Pick<
  AgentVersionDto,
  | "name"
  | "description"
  | "systemPrompt"
  | "modelId"
  | "openingQuestions"
  | "citeSources"
  | "onlyFromSources"
  | "memoryEnabled"
  | "answerLength"
  | "refusedTopics"
  | "kbIds"
  | "toolIds"
  | "pipelineIds"
>;

export function snapshotOf(source: AgentVersionDto | AgentDraft): ConfigSnapshot {
  return {
    name: source.name,
    description: source.description,
    systemPrompt: source.systemPrompt,
    modelId: normalizeModelId(source.modelId),
    openingQuestions: source.openingQuestions.map((q) => q.trim()).filter(Boolean),
    citeSources: source.citeSources,
    onlyFromSources: source.onlyFromSources,
    memoryEnabled: source.memoryEnabled,
    answerLength: source.answerLength,
    refusedTopics: source.refusedTopics,
    kbIds: source.kbIds,
    toolIds: source.toolIds,
    pipelineIds: [...(source.pipelineIds ?? [])],
  };
}

const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** Quiet one-line metadata for a version row. */
export function versionMeta(v: ConfigSnapshot): string[] {
  return [
    normalizeModelId(v.modelId),
    plural(v.kbIds.length, "KB"),
    plural(v.toolIds.length, "tool"),
    v.answerLength,
  ];
}

const onOff = (b: boolean) => (b ? "on" : "off");
const sameSet = (a: readonly string[], b: readonly string[]) =>
  a.length === b.length && a.every((x) => b.includes(x));

/** Settings that differ, read as "this version → the other"; the prompt is diffed separately. */
export function configChanges(from: ConfigSnapshot, to: ConfigSnapshot): DraftChange[] {
  const out: DraftChange[] = [];
  const text = (label: string, a: string, b: string) => {
    if (a.trim() !== b.trim()) out.push({ label, from: a.trim() || "—", to: b.trim() || "—" });
  };
  const flag = (label: string, a: boolean, b: boolean) => {
    if (a !== b) out.push({ label, from: onOff(a), to: onOff(b) });
  };
  const ids = (label: string, unit: string, a: readonly string[], b: readonly string[]) => {
    if (!sameSet(a, b))
      out.push({ label, from: plural(a.length, unit), to: plural(b.length, unit) });
  };
  text("Name", from.name, to.name);
  text("Description", from.description, to.description);
  text("Model", from.modelId, to.modelId);
  text("Answer length", from.answerLength, to.answerLength);
  ids("Knowledge", "KB", from.kbIds, to.kbIds);
  ids("Tools", "tool", from.toolIds, to.toolIds);
  ids("Pipelines", "pipeline", from.pipelineIds ?? [], to.pipelineIds ?? []);
  flag("Cite sources", from.citeSources, to.citeSources);
  flag("Only from sources", from.onlyFromSources, to.onlyFromSources);
  flag("Memory", from.memoryEnabled, to.memoryEnabled);
  text("Refused topics", from.refusedTopics, to.refusedTopics);
  if (from.openingQuestions.join("\n") !== to.openingQuestions.join("\n")) {
    out.push({
      label: "Opening questions",
      from: plural(from.openingQuestions.length, "question"),
      to: plural(to.openingQuestions.length, "question"),
    });
  }
  return out;
}

export interface DiffLine {
  kind: "same" | "add" | "del";
  text: string;
}

/** A prompt line; a `change` pairs a removed line with its replacement, diffed word by word. */
export interface PromptRow {
  kind: "same" | "add" | "del" | "change";
  text: string;
  words?: DiffLine[];
}

// Prompts are short; past this the LCS table would cost more than the diff is worth.
const MAX_DIFF_TOKENS = 1500;

/** Longest-common-subsequence diff of two token lists; `del` tokens exist only in `x`. */
function diffTokens(x: readonly string[], y: readonly string[]): DiffLine[] {
  if (x.length > MAX_DIFF_TOKENS || y.length > MAX_DIFF_TOKENS) {
    if (x.join("\u0000") === y.join("\u0000")) return x.map((text) => ({ kind: "same", text }));
    return [
      ...x.map((text) => ({ kind: "del" as const, text })),
      ...y.map((text) => ({ kind: "add" as const, text })),
    ];
  }
  const w = y.length + 1;
  const lcs = new Uint16Array((x.length + 1) * w);
  for (let i = x.length - 1; i >= 0; i--) {
    for (let j = y.length - 1; j >= 0; j--) {
      lcs[i * w + j] =
        x[i] === y[j]
          ? (lcs[(i + 1) * w + j + 1] ?? 0) + 1
          : Math.max(lcs[(i + 1) * w + j] ?? 0, lcs[i * w + j + 1] ?? 0);
    }
  }
  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < x.length && j < y.length) {
    if (x[i] === y[j]) {
      out.push({ kind: "same", text: x[i] ?? "" });
      i++;
      j++;
    } else if ((lcs[(i + 1) * w + j] ?? 0) >= (lcs[i * w + j + 1] ?? 0)) {
      out.push({ kind: "del", text: x[i++] ?? "" });
    } else {
      out.push({ kind: "add", text: y[j++] ?? "" });
    }
  }
  while (i < x.length) out.push({ kind: "del", text: x[i++] ?? "" });
  while (j < y.length) out.push({ kind: "add", text: y[j++] ?? "" });
  return out;
}

/** Line diff from `a` to `b`. */
export function lineDiff(a: string, b: string): DiffLine[] {
  return diffTokens(a.split("\n"), b.split("\n"));
}

/** Word diff that keeps whitespace, so joining the `same` and `add` parts rebuilds `b`. */
export function wordDiff(a: string, b: string): DiffLine[] {
  // Each word carries the whitespace before it, so text appended after a line's last word
  // diffs as an addition instead of rewriting that word.
  const words = (s: string) => s.match(/\s*\S+|\s+/g) ?? [];
  const out: DiffLine[] = [];
  for (const part of diffTokens(words(a), words(b))) {
    const last = out[out.length - 1];
    if (last?.kind === part.kind) last.text += part.text;
    else out.push({ ...part });
  }
  return out;
}

/**
 * Line diff where each removed line directly followed by an added one becomes a `change` row,
 * so a one-word edit in a long paragraph reads as that word, not as two whole paragraphs.
 */
export function promptDiff(a: string, b: string): PromptRow[] {
  const lines = lineDiff(a, b);
  const out: PromptRow[] = [];
  let k = 0;
  while (k < lines.length) {
    const line = lines[k] as DiffLine;
    if (line.kind !== "del") {
      out.push(line);
      k++;
      continue;
    }
    let d = k;
    while (lines[d]?.kind === "del") d++;
    let e = d;
    while (lines[e]?.kind === "add") e++;
    const dels = lines.slice(k, d);
    const adds = lines.slice(d, e);
    const paired = Math.min(dels.length, adds.length);
    for (let p = 0; p < paired; p++) {
      const from = dels[p]?.text ?? "";
      const to = adds[p]?.text ?? "";
      out.push({ kind: "change", text: to, words: wordDiff(from, to) });
    }
    out.push(...dels.slice(paired), ...adds.slice(paired));
    k = e;
  }
  return out;
}

/** "28 Nov 2026, 08:00" in the viewer's locale; the raw value if it does not parse. */
export function formatPublishedAt(iso: string, locale?: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString(locale, {
    day: "numeric",
    month: "short",
    year: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}
