import { useCallback, useEffect, useRef, useState } from "react";
import { failureOf } from "../../lib/resource";

export type SaveState = "idle" | "saving" | "saved";

/** How long "Saved" stays before fading back to nothing. */
export const SAVED_VISIBLE_MS = 2000;

export interface SaveStatus {
  state: SaveState;
  error: string | null;
  saving: boolean;
  /** Runs one save; resolves to its result, or `null` after recording the error. */
  run: <T>(save: () => Promise<T>) => Promise<T | null>;
  dismissError: () => void;
}

/**
 * Shared save feedback for admin settings: a transient "Saved" that clears itself instead of a
 * permanent banner that shifts the layout, plus one dismissible error.
 */
export function useSaveStatus(visibleMs = SAVED_VISIBLE_MS): SaveStatus {
  const [state, setState] = useState<SaveState>("idle");
  const [error, setError] = useState<string | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      if (timer.current) clearTimeout(timer.current);
    };
  }, []);

  const run = useCallback(
    async <T>(save: () => Promise<T>): Promise<T | null> => {
      if (timer.current) clearTimeout(timer.current);
      setState("saving");
      setError(null);
      try {
        const out = await save();
        if (mounted.current) {
          setState("saved");
          timer.current = setTimeout(() => {
            if (mounted.current) setState("idle");
          }, visibleMs);
        }
        return out;
      } catch (err) {
        if (mounted.current) {
          setState("idle");
          setError(failureOf(err).message);
        }
        return null;
      }
    },
    [visibleMs],
  );

  const dismissError = useCallback(() => setError(null), []);
  return { state, error, saving: state === "saving", run, dismissError };
}
