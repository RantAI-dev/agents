// One confirm-token action (promote, revoke) outside React, so its guards are testable.
//
// The first request carries no token: the server answers `409 approval_required` with the impact
// and a short-lived token bound to those facts. Only a click on the shown impact sends the token.
// When the facts change or the token ages out, the server refuses it with a fresh one; the dialog
// shows the new impact and waits for another click. A token past its expiry is never sent: the
// controller asks for a fresh impact instead. Each token gets one Idempotency-Key, so a retry
// after a dropped connection is the same request.

import { ApiRequestError, type AssetApproval, assetApprovalOf } from "@rantai/api-client";

export type ApprovalPhase = "idle" | "checking" | "review" | "confirming" | "done" | "failed";

/** Why the dialog is showing a newer impact than the one first read. */
export type ApprovalNotice = "expired" | "changed" | null;

export interface ApprovalState<R> {
  phase: ApprovalPhase;
  approval: AssetApproval | null;
  notice: ApprovalNotice;
  /** A failure the person can retry from the same dialog. */
  error: string | null;
  /** `forbidden` and `gone` end the flow: nothing the person can confirm will help. */
  failure: "forbidden" | "gone" | "other" | null;
  result: R | null;
}

export interface ApprovalDeps<R> {
  /** Sends the action; `token` is `null` for the impact-reading first call. */
  send: (token: string | null, idempotencyKey: string) => Promise<R>;
  copy?: Partial<ApprovalCopy>;
  newKey?: () => string;
  now?: () => number;
}

export interface ApprovalCopy {
  forbidden: string;
  gone: string;
  failed: string;
}

const DEFAULT_COPY: ApprovalCopy = {
  forbidden: "You don’t have permission to do this.",
  gone: "This image is no longer available.",
  failed: "That didn’t go through. Try again.",
};

const IDLE = {
  phase: "idle",
  approval: null,
  notice: null,
  error: null,
  failure: null,
  result: null,
} as const;

function serverMessage(err: unknown, fallback: string): string {
  return err instanceof ApiRequestError && err.status < 500 ? err.detail || fallback : fallback;
}

export function createApprovalFlow<R>(deps: ApprovalDeps<R>) {
  const copy = { ...DEFAULT_COPY, ...deps.copy };
  const newKey = deps.newKey ?? (() => crypto.randomUUID());
  const now = deps.now ?? (() => Date.now());
  let state: ApprovalState<R> = { ...IDLE };
  const listeners = new Set<() => void>();
  /** One key per token; the impact read without a token gets its own. */
  const keys = new Map<string, string>();
  /** Bumped by cancel, so a late answer never reopens a closed dialog. */
  let run = 0;

  const set = (next: Partial<ApprovalState<R>>) => {
    state = { ...state, ...next };
    for (const l of listeners) l();
  };
  const keyFor = (token: string | null) => {
    const slot = token ?? "";
    const key = keys.get(slot) ?? newKey();
    keys.set(slot, key);
    return key;
  };
  const fail = (err: unknown, mine: number, retryable: boolean) => {
    if (mine !== run) return;
    if (err instanceof ApiRequestError && err.status === 403) {
      set({ phase: "failed", failure: "forbidden", error: copy.forbidden });
      return;
    }
    if (err instanceof ApiRequestError && err.status === 404) {
      set({ phase: "failed", failure: "gone", error: copy.gone });
      return;
    }
    const error = serverMessage(err, copy.failed);
    set(
      retryable
        ? { phase: "review", error }
        : { phase: "failed", failure: "other", error, approval: null },
    );
  };

  const read = async (notice: ApprovalNotice) => {
    const mine = ++run;
    set({ phase: "checking", error: null, failure: null, notice });
    keys.delete("");
    try {
      const result = await deps.send(null, keyFor(null));
      if (mine === run) set({ phase: "done", result });
    } catch (err) {
      const approval = assetApprovalOf(err);
      if (approval) {
        if (mine === run) set({ phase: "review", approval });
        return;
      }
      fail(err, mine, false);
    }
  };

  const expired = () => {
    const at = state.approval ? Date.parse(state.approval.expiresAt) : Number.NaN;
    return Number.isFinite(at) && now() >= at;
  };

  return {
    get: () => state,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    /** Reads the impact. Does nothing while a request is already out. */
    start() {
      if (state.phase === "checking" || state.phase === "confirming") return;
      void read(null);
    },
    /** Whether the token on screen has aged out; the confirm button then reads the impact again. */
    expired,
    async confirm() {
      if (state.phase !== "review" || !state.approval) return;
      if (expired()) {
        await read("expired");
        return;
      }
      const token = state.approval.confirmToken;
      const mine = ++run;
      set({ phase: "confirming", error: null });
      try {
        const result = await deps.send(token, keyFor(token));
        if (mine === run) set({ phase: "done", result, notice: null });
      } catch (err) {
        const fresh = assetApprovalOf(err);
        if (fresh) {
          // Never confirm the new impact on the person's behalf: show it and wait for a click.
          if (mine === run) {
            set({
              phase: "review",
              approval: fresh,
              notice: expired() ? "expired" : "changed",
            });
          }
          return;
        }
        fail(err, mine, !(err instanceof ApiRequestError) || err.status >= 500 || err.isNetwork);
      }
    },
    cancel() {
      run++;
      keys.clear();
      set({ ...IDLE });
    },
  };
}

export type ApprovalFlow<R> = ReturnType<typeof createApprovalFlow<R>>;
