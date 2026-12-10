// Whether a built-in agent (Just Chat, Knowledge Chat) answers with RantAI's maintained default
// instructions. The server decides for the saved version (`usesDefaultPrompt`); this mirrors it
// for the unsaved draft so the editor shows the right state before saving.

export interface DefaultPromptState {
  /** The agent is one of the two built-in agents. */
  builtIn: boolean;
  /** The saved version uses the default (empty, or the text it was originally seeded with). */
  savedUsesDefault: boolean;
  /** The saved version's instructions. */
  savedPrompt: string;
}

/** True when the draft would still answer with the default instructions once saved. */
export function draftUsesDefault(state: DefaultPromptState, draftPrompt: string): boolean {
  if (!state.builtIn) return false;
  if (draftPrompt.trim() === "") return true;
  return state.savedUsesDefault && draftPrompt === state.savedPrompt;
}
