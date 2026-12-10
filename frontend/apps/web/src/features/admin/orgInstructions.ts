// Pure rules behind Admin → AI policy → Organization instructions. The server normalises and
// validates again on save (`agents-core::ai_policy::OrgInstructions`).

/** Mirrors `MAX_ORG_INSTRUCTIONS_CHARS` on the server. */
export const MAX_ORG_INSTRUCTIONS_CHARS = 3000;

/** What the server stores: line endings unified, outer whitespace trimmed. */
export function normalizeInstructions(text: string): string {
  return text.replace(/\r\n?/g, "\n").trim();
}

/** Characters as the server counts them (Unicode scalar values), after normalising. */
export function instructionsLength(text: string): number {
  return [...normalizeInstructions(text)].length;
}

/** A draft differs from what is saved only if it would store something different. */
export function isDirty(draft: string, saved: string): boolean {
  return normalizeInstructions(draft) !== saved;
}

/**
 * How the draft follows the saved text. An untouched draft follows every save, including
 * someone else's. An edited draft is never overwritten; `stale` tells the person the saved text
 * moved underneath them, so saving would replace a newer version.
 */
export function followSaved(
  draft: string,
  base: string,
  saved: string,
): { draft: string; base: string; stale: boolean } {
  if (!isDirty(draft, base)) return { draft: saved, base: saved, stale: false };
  if (!isDirty(draft, saved)) return { draft, base: saved, stale: false };
  return { draft, base, stale: base !== saved };
}
