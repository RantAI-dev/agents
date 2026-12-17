// The server's Motion switches (spec §9, release order): authoring, review, agent edits and export
// can each be turned off. `/v1/me` says which are on; a refusal mid-session turns one off here, so
// every surface shows the same paused line instead of a generic error.

import { ApiRequestError, type RantaiApi } from "@rantai/api-client";
import { useEffect, useSyncExternalStore } from "react";

export type MotionSwitch = "authoring" | "review" | "proposals" | "export";
export type MotionSwitches = Readonly<Record<MotionSwitch, boolean>>;

export const ALL_ON: MotionSwitches = {
  authoring: true,
  review: true,
  proposals: true,
  export: true,
};

/** What each surface says while its switch is off. One line, no blame, no action. */
export const PAUSED_COPY: Readonly<Record<MotionSwitch, string>> = {
  authoring: "Drafting films is paused.",
  review: "Comments are paused. Existing threads stay readable.",
  proposals: "Agent edits are paused.",
  export: "Export is paused.",
};

/** A missing `motion` object, or a missing field, means on: older servers never send it. */
export function switchesFromMe(me: unknown): MotionSwitches {
  const motion =
    me && typeof me === "object" && "motion" in me ? (me as { motion: unknown }).motion : null;
  if (!motion || typeof motion !== "object") return ALL_ON;
  const flags = motion as Partial<Record<MotionSwitch, unknown>>;
  const on = (key: MotionSwitch) => flags[key] !== false;
  return {
    authoring: on("authoring"),
    review: on("review"),
    proposals: on("proposals"),
    export: on("export"),
  };
}

/**
 * The single rule for "the server turned this off": a 403 or 409 whose code mentions `disabled`
 * or `paused`. Adjust it here and nowhere else.
 */
export function isPausedRefusal(err: unknown): boolean {
  if (!(err instanceof ApiRequestError)) return false;
  if (err.status !== 403 && err.status !== 409) return false;
  const code = `${err.serverCode ?? ""} ${err.code}`.toLowerCase();
  return code.includes("disabled") || code.includes("paused");
}

let state: MotionSwitches = ALL_ON;
const listeners = new Set<() => void>();
const loads = new WeakMap<object, Promise<void>>();

function set(next: MotionSwitches) {
  if (
    next.authoring === state.authoring &&
    next.review === state.review &&
    next.proposals === state.proposals &&
    next.export === state.export
  ) {
    return;
  }
  state = next;
  for (const l of [...listeners]) l();
}

/** The switch was found off by a refusal: every surface that reads it shows its paused line. */
export function pauseMotion(which: MotionSwitch): void {
  set({ ...state, [which]: false });
}

/**
 * If `err` is the server saying `which` is off, records it and returns true. Callers then show
 * `PAUSED_COPY[which]` and keep whatever the person typed.
 */
export function pausedBy(err: unknown, which: MotionSwitch): boolean {
  if (!isPausedRefusal(err)) return false;
  pauseMotion(which);
  return true;
}

/** Reads `/v1/me` once per client; a failure (a signed-out guest, offline) leaves all on. */
export function loadMotionSwitches(api: Pick<RantaiApi, "getMe">): Promise<void> {
  const known = loads.get(api);
  if (known) return known;
  const load = api.getMe().then(
    (me) => set(switchesFromMe(me)),
    () => undefined,
  );
  loads.set(api, load);
  return load;
}

export function motionSwitches(): MotionSwitches {
  return state;
}

/** Tests only: sets the switches directly (all on by default). */
export function resetMotionSwitches(next: MotionSwitches = ALL_ON): void {
  set(next);
}

export function subscribeMotionSwitches(l: () => void): () => void {
  listeners.add(l);
  return () => listeners.delete(l);
}
const snapshot = () => state;

/** The current switches; with `api`, loads them from `/v1/me` the first time. */
export function useMotionSwitches(api?: Pick<RantaiApi, "getMe">): MotionSwitches {
  useEffect(() => {
    if (api) void loadMotionSwitches(api);
  }, [api]);
  return useSyncExternalStore(subscribeMotionSwitches, snapshot, snapshot);
}
