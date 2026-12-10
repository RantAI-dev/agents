// Pure rules behind Admin → AI policy → Instructions → Default behaviour. The server normalises,
// validates and stamps `basedOn` again on save (`default-behaviour.md`, Storage).
import type { DefaultPromptDto, PlatformRuleWhen } from "@rantai/api-client";
import { normalizeInstructions } from "./orgInstructions";

/** Mirrors the server's limit on an override's text. */
export const MAX_OVERRIDE_CHARS = 6000;

export type OverrideStatus = "default" | "customised" | "outdated";

export function overrideStatus(row: DefaultPromptDto): OverrideStatus {
  if (!row.override) return "default";
  return row.override.outdated ? "outdated" : "customised";
}

/** Where editing starts: the saved override, or RantAI's text to adapt. */
export function editorStart(row: DefaultPromptDto): string {
  return row.override?.text ?? row.text;
}

/**
 * What saving a draft stores. Text identical to RantAI's default is no override at all, so the
 * organization keeps following updates instead of freezing a copy.
 */
export function overrideToSave(draft: string, row: DefaultPromptDto): { text: string } | null {
  const text = normalizeInstructions(draft);
  return text === normalizeInstructions(row.text) ? null : { text };
}

const WHEN: Record<PlatformRuleWhen, string> = {
  always: "Always",
  canvases_on: "When canvases are on",
  canvases_off: "When canvases are off",
  knowledge_tools: "When the agent searches knowledge",
  tool_loop: "When the agent uses tools",
};

export function whenLabel(when: PlatformRuleWhen): string {
  return WHEN[when];
}
