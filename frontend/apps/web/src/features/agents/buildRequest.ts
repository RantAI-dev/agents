// The editor's Build panel: a plain-language change request turned into field edits plus the
// diff shown back to the user. Deterministic on purpose, so nothing changes that the diff hides.

import { type AgentDraft, asAnswerLength } from "./agentDraft";

export interface DraftChange {
  label: string;
  from: string;
  to: string;
}

export interface BuildResult {
  draft: AgentDraft;
  changes: DraftChange[];
}

export const capitalize = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);
export const onOff = (v: boolean) => (v ? "On" : "Off");

function lengthFrom(text: string): AgentDraft["answerLength"] | null {
  if (/\b(short|shorter|brief|concise|terse)\b/.test(text)) return "short";
  if (/\b(thorough|detailed|longer|in depth|in-depth)\b/.test(text)) return "thorough";
  if (/\bbalanced\b/.test(text)) return "balanced";
  return null;
}

function citeFrom(text: string): boolean | null {
  if (/\b(don'?t|do not|stop|no)\s+(cite|citing|citations|sources)\b/.test(text)) return false;
  if (/\bcit(e|es|ing|ation|ations)\b/.test(text)) return true;
  return null;
}

function memoryFrom(text: string): boolean | null {
  if (/\b(no|disable|turn off|without)\s+memory\b|\bforget\b/.test(text)) return false;
  if (/\b(enable|turn on|use|with)\s+memory\b|\bremember\b/.test(text)) return true;
  return null;
}

function riskFrom(text: string): AgentDraft["riskTier"] | null {
  const m = /\b(low|medium|high)[\s-]risk\b|\brisk(?: tier)?(?: to)?\s+(low|medium|high)\b/.exec(
    text,
  );
  const tier = m?.[1] ?? m?.[2];
  return tier === "low" || tier === "medium" || tier === "high" ? tier : null;
}

const RENAME = /\b(?:rename(?: it)? to|call it|name it)\s+["“]?([^"”.,]+)["”]?/i;
const REFUSE = /\b(?:refuse|never discuss|don'?t (?:talk|answer) about|avoid)\s+([^.]+)/i;

/** Splits on "and" / commas so "make answers short and cite sources" yields two edits. */
function clauses(request: string): string[] {
  return request
    .split(/,|;|\band\b|\bthen\b/i)
    .map((c) => c.trim())
    .filter(Boolean);
}

export function applyBuildRequest(draft: AgentDraft, request: string): BuildResult {
  let next: AgentDraft = { ...draft };
  const changes: DraftChange[] = [];
  const leftovers: string[] = [];

  const rename = RENAME.exec(request);
  if (rename?.[1]) {
    const name = rename[1].trim();
    if (name && name !== next.name) {
      changes.push({ label: "Name", from: next.name || "—", to: name });
      next = { ...next, name };
    }
  }

  for (const clause of clauses(request)) {
    const text = clause.toLowerCase();
    if (RENAME.test(clause)) continue;
    let matched = false;

    const length = lengthFrom(text);
    if (length) {
      matched = true;
      if (length !== next.answerLength) {
        changes.push({
          label: "Answer length",
          from: capitalize(next.answerLength),
          to: capitalize(length),
        });
        next = { ...next, answerLength: asAnswerLength(length) };
      }
    }
    if (/\bonly (?:from|use|answer from)\b.*\b(sources?|documents?|docs|knowledge)\b/.test(text)) {
      matched = true;
      if (!next.onlyFromSources) {
        changes.push({ label: "Answer only from sources", from: "Off", to: "On" });
        next = { ...next, onlyFromSources: true };
      }
    } else {
      const cite = citeFrom(text);
      if (cite !== null) {
        matched = true;
        if (cite !== next.citeSources) {
          changes.push({ label: "Cite sources", from: onOff(next.citeSources), to: onOff(cite) });
          next = { ...next, citeSources: cite };
        }
      }
    }
    const memory = memoryFrom(text);
    if (memory !== null) {
      matched = true;
      if (memory !== next.memoryEnabled) {
        changes.push({ label: "Memory", from: onOff(next.memoryEnabled), to: onOff(memory) });
        next = { ...next, memoryEnabled: memory };
      }
    }
    const risk = riskFrom(text);
    if (risk) {
      matched = true;
      if (risk !== next.riskTier) {
        changes.push({ label: "Risk tier", from: capitalize(next.riskTier), to: capitalize(risk) });
        next = { ...next, riskTier: risk };
      }
    }
    const refuse = REFUSE.exec(clause);
    if (refuse?.[1]) {
      matched = true;
      const topic = refuse[1].trim();
      const refusedTopics = next.refusedTopics ? `${next.refusedTopics}\n${topic}` : topic;
      changes.push({ label: "Refused topics", from: "", to: `+ ${topic}` });
      next = { ...next, refusedTopics };
    }
    if (!matched) leftovers.push(clause);
  }

  if (leftovers.length > 0) {
    const line = sentence(leftovers.join(", "));
    const systemPrompt = next.systemPrompt ? `${next.systemPrompt.trimEnd()}\n${line}` : line;
    changes.push({ label: "Instructions", from: "", to: `+ ${line}` });
    next = { ...next, systemPrompt };
  }
  return { draft: next, changes };
}

function sentence(text: string): string {
  const t = text.trim();
  const capped = t.charAt(0).toUpperCase() + t.slice(1);
  return /[.!?]$/.test(capped) ? capped : `${capped}.`;
}
