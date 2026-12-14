export interface IncognitoCopy {
  topLabel: string;
  greeting: string;
  placeholder: string;
  /** Calm note shown in the composer while incognito; null when off. */
  note: string | null;
  toggleLabel: string;
}

export const INCOGNITO_NOTE = "This chat won't appear in history or update memory.";

export function incognitoCopy(on: boolean, firstName: string): IncognitoCopy {
  if (on) {
    return {
      topLabel: "Incognito chat",
      greeting: "You're incognito",
      placeholder: "Ask anything privately…",
      note: INCOGNITO_NOTE,
      toggleLabel: "Turn off incognito",
    };
  }
  return {
    topLabel: "New chat",
    greeting: `Good to see you, ${firstName}`,
    placeholder: "Ask, create, or start a task…",
    note: null,
    toggleLabel: "Turn on incognito",
  };
}

export type WorkspaceView =
  | "chat"
  | "search"
  | "projects"
  | "agents"
  | "prisms"
  | "tools"
  | "knowledge";

export interface WorkspaceState {
  incognito: boolean;
  view: WorkspaceView;
}

export type WorkspaceAction =
  | { type: "toggle-incognito" }
  | { type: "new-chat" }
  | { type: "navigate"; view: WorkspaceView };

/** The top-bar toggle lives only on the empty New chat screen, on or off. */
export function offersIncognito(view: WorkspaceView, hasThread: boolean): boolean {
  return view === "chat" && !hasThread;
}

export const INITIAL_WORKSPACE: WorkspaceState = { incognito: false, view: "chat" };

/**
 * Incognito belongs to the chat being composed: turning it on returns to the composer,
 * and starting a new chat or leaving for another page ends it.
 */
export function workspaceReducer(state: WorkspaceState, action: WorkspaceAction): WorkspaceState {
  switch (action.type) {
    case "toggle-incognito":
      return { incognito: !state.incognito, view: "chat" };
    case "new-chat":
      return { incognito: false, view: "chat" };
    case "navigate":
      return { incognito: false, view: action.view };
  }
}

/** Phones start with the sidebar folded so the composer is visible. */
export function startsCollapsed(): boolean {
  return (
    typeof window !== "undefined" && (window.matchMedia?.("(max-width: 760px)").matches ?? false)
  );
}
