// Appearance, Capabilities, Notifications and Privacy toggles, persisted in the personalization
// row's `preferencesJson`. The server replaces that JSON wholesale on PATCH, so every save sends
// the full merged object, keeping keys this build doesn't know about.

import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";

export type ChatWidth = "narrow" | "standard" | "wide";

export interface Preferences {
  chatWidth: ChatWidth;
  prisms: boolean;
  charts: boolean;
  createFiles: boolean;
  suggestTools: boolean;
  notifyFinished: boolean;
  notifyScheduled: boolean;
  emailMentions: boolean;
  emailShared: boolean;
  improveModels: boolean;
}

export type BooleanPreference = Exclude<keyof Preferences, "chatWidth">;

export const DEFAULT_PREFERENCES: Preferences = {
  chatWidth: "standard",
  prisms: true,
  charts: true,
  createFiles: true,
  suggestTools: true,
  notifyFinished: true,
  notifyScheduled: true,
  emailMentions: true,
  emailShared: false,
  // Off unless the user opts in: never share training data by default.
  improveModels: false,
};

function asObject(json: unknown): Record<string, unknown> {
  return json !== null && typeof json === "object" && !Array.isArray(json)
    ? (json as Record<string, unknown>)
    : {};
}

/** Reads stored JSON leniently: a missing or mistyped key falls back to its default. */
export function readPreferences(json: unknown): Preferences {
  const raw = asObject(json);
  const out: Preferences = { ...DEFAULT_PREFERENCES };
  for (const key of Object.keys(DEFAULT_PREFERENCES) as (keyof Preferences)[]) {
    const value = raw[key];
    if (key === "chatWidth") {
      if (value === "narrow" || value === "standard" || value === "wide") out.chatWidth = value;
    } else if (typeof value === "boolean") {
      out[key] = value;
    }
  }
  return out;
}

/** The stored JSON with `prefs` written over it; unknown keys survive. */
export function mergePreferences(stored: unknown, prefs: Preferences): Record<string, unknown> {
  return { ...asObject(stored), ...prefs };
}

export async function savePreferences(
  api: RantaiApi,
  stored: unknown,
  prefs: Preferences,
): Promise<unknown> {
  const saved = await api.updatePersonalization({
    preferencesJson: mergePreferences(stored, prefs),
  });
  return saved.preferencesJson;
}

let prismsOn = DEFAULT_PREFERENCES.prisms;
const listeners = new Set<() => void>();

/** Applies the preferences an open chat follows: its width, and whether code becomes a Prism. */
export function applyPreferences({ chatWidth, prisms }: Preferences): void {
  if (typeof document !== "undefined") document.documentElement.dataset.chatWidth = chatWidth;
  if (prisms === prismsOn) return;
  prismsOn = prisms;
  for (const notify of listeners) notify();
}

function subscribe(notify: () => void): () => void {
  listeners.add(notify);
  return () => listeners.delete(notify);
}

export const prismsEnabled = (): boolean => prismsOn;

/** Whether the person keeps Prisms on, followed live while settings are open over the chat. */
export function usePrismsEnabled(): boolean {
  return useSyncExternalStore(subscribe, prismsEnabled, prismsEnabled);
}

export interface PreferencesState {
  prefs: Preferences;
  /** False until the saved copy has loaded; panes disable their controls until then. */
  ready: boolean;
  status: "idle" | "saving" | "saved" | "error";
  error: string | null;
  set: <K extends keyof Preferences>(key: K, value: Preferences[K]) => void;
  retry: () => void;
}

/**
 * Loads saved preferences and writes each change straight back, optimistically. Saves run one at
 * a time and revert to the last confirmed server snapshot if a write fails.
 */
export function usePreferences(api: RantaiApi): PreferencesState {
  const [prefs, setPrefs] = useState<Preferences>(DEFAULT_PREFERENCES);
  const [ready, setReady] = useState(false);
  const [status, setStatus] = useState<PreferencesState["status"]>("idle");
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const stored = useRef<unknown>({});
  const latest = useRef(prefs);
  const pending = useRef(0);
  const chain = useRef<Promise<unknown>>(Promise.resolve());

  useEffect(() => {
    if (attempt < 0) return;
    let active = true;
    setStatus("idle");
    setError(null);
    api
      .getPersonalization()
      .then((p) => {
        if (!active) return;
        stored.current = p.preferencesJson;
        latest.current = readPreferences(p.preferencesJson);
        setPrefs(latest.current);
        applyPreferences(latest.current);
        setReady(true);
      })
      .catch((err) => {
        if (!active) return;
        setError(failureOf(err).message);
        setStatus("error");
      });
    return () => {
      active = false;
    };
  }, [api, attempt]);

  const set = useCallback(
    <K extends keyof Preferences>(key: K, value: Preferences[K]) => {
      const next = { ...latest.current, [key]: value };
      latest.current = next;
      setPrefs(next);
      applyPreferences(next);
      setStatus("saving");
      setError(null);
      const ticket = ++pending.current;
      const save = chain.current.then(() => savePreferences(api, stored.current, latest.current));
      chain.current = save.catch(() => undefined);
      save
        .then((json) => {
          stored.current = json;
          if (ticket === pending.current) setStatus("saved");
        })
        .catch((err) => {
          if (ticket !== pending.current) return;
          const confirmed = readPreferences(stored.current);
          latest.current = confirmed;
          setPrefs(confirmed);
          applyPreferences(confirmed);
          setError(failureOf(err).message);
          setStatus("error");
        });
    },
    [api],
  );

  const retry = useCallback(() => setAttempt((n) => n + 1), []);

  return { prefs, ready, status, error, set, retry };
}
