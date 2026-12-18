// One proposal card's quote and approval, outside React so its guards are testable.
//
// The server prices exactly one quote per proposal at a time and each re-quote supersedes the
// last, so re-quotes run one at a time, in edit order. Generate sends at most one request per
// quote, always with the same Idempotency-Key, and only while the card shows what that quote
// prices. A stale quote comes back as 409; the card re-prices and waits for a fresh click.
// Declining is the same: one request per click, one key per reason, and never after an approval.

import {
  ApiRequestError,
  type ImageDeclineReason,
  type ImageGenerationDto,
  type ImageModelDto,
  type ImageProposalDto,
  proposalSettledReason,
  staleQuoteReason,
} from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";
import {
  type ImageDraft,
  type ImageQuote,
  canApprove,
  draftKey,
  fitToModel,
  quoteFromProposal,
  quoteFromResponse,
  requoteBody,
  sameDraft,
} from "./proposalModel";

export type ProposalApi = Pick<
  RantaiApi,
  "requoteImageGeneration" | "createImageGeneration" | "declineImageGeneration"
>;

export interface ProposalState {
  draft: ImageDraft;
  quote: ImageQuote;
  /** An edit is waiting for its debounce or its re-quote. */
  quoting: boolean;
  quoteError: string | null;
  approving: boolean;
  approveError: string | null;
  /** The quote moved on after Generate was pressed; the new price needs a fresh click. */
  priceChanged: boolean;
  /** The server no longer lets this proposal change or be approved. */
  closed: string | null;
  declining: boolean;
  declineError: string | null;
  /** The server recorded the decline; nothing will be generated. */
  declined: boolean;
  job: ImageGenerationDto | null;
}

export interface ProposalDeps {
  api: ProposalApi;
  chatId: string;
  proposal: ImageProposalDto;
  /** The enabled models, read when the model changes. */
  models: () => readonly ImageModelDto[];
  newKey?: () => string;
  now?: () => number;
  debounceMs?: number;
  setTimer?: (run: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export const REQUOTE_DEBOUNCE_MS = 450;

const CLOSED_COPY = "This proposal can no longer be changed. Ask for a new image instead.";

function messageOf(err: unknown, fallback: string): string {
  return err instanceof ApiRequestError ? err.detail || fallback : fallback;
}

export function createProposalController(deps: ProposalDeps) {
  const newKey = deps.newKey ?? (() => crypto.randomUUID());
  const now = deps.now ?? (() => Date.now());
  const debounceMs = deps.debounceMs ?? REQUOTE_DEBOUNCE_MS;
  const setTimer = deps.setTimer ?? ((run, ms) => setTimeout(run, ms));
  const clearTimer = deps.clearTimer ?? ((h) => clearTimeout(h as ReturnType<typeof setTimeout>));
  const initial = quoteFromProposal(deps.proposal);

  let state: ProposalState = {
    draft: initial.draft,
    quote: initial,
    quoting: false,
    quoteError: null,
    approving: false,
    approveError: null,
    priceChanged: false,
    closed: deps.proposal.status === "proposed" ? null : CLOSED_COPY,
    declining: false,
    declineError: null,
    declined: deps.proposal.status === "declined",
    job: null,
  };
  const listeners = new Set<() => void>();
  let timer: unknown = null;
  let inFlight = false;
  let disposed = false;
  /** A failed re-quote, so retrying the same draft reuses its key. */
  let failed: { key: string; draft: string } | null = null;
  /** One key per quote: every retry of one approval is the same request to the server. */
  const approvalKeys = new Map<string, string>();
  const declineKeys = new Map<ImageDeclineReason, string>();

  const set = (next: Partial<ProposalState>) => {
    if (disposed) return;
    state = { ...state, ...next };
    for (const l of listeners) l();
  };

  const requote = async (forced: boolean) => {
    timer = null;
    if (inFlight || disposed || state.closed) return;
    const sent = state.draft;
    if (!forced && sameDraft(sent, state.quote.draft)) {
      set({ quoting: false });
      return;
    }
    const sentKey = draftKey(sent);
    const key = failed && failed.draft === sentKey ? failed.key : newKey();
    inFlight = true;
    set({ quoting: true, quoteError: null });
    try {
      const res = await deps.api.requoteImageGeneration(
        deps.proposal.proposalId,
        requoteBody(sent),
        key,
      );
      failed = null;
      const quote = quoteFromResponse(res);
      // The server may resolve defaults; while nothing changed since, show exactly what it priced.
      const draft = draftKey(state.draft) === sentKey ? quote.draft : state.draft;
      inFlight = false;
      set({ quote, draft, quoting: !sameDraft(draft, quote.draft) });
    } catch (err) {
      inFlight = false;
      if (err instanceof ApiRequestError && err.status === 409) {
        set({ quoting: false, closed: CLOSED_COPY });
        return;
      }
      failed = { key, draft: sentKey };
      set({ quoting: false, quoteError: messageOf(err, "Couldn’t update the price.") });
      if (draftKey(state.draft) !== sentKey) schedule();
      return;
    }
    if (state.quoting) schedule();
  };

  function schedule(ms = debounceMs) {
    if (timer !== null) clearTimer(timer);
    timer = setTimer(() => void requote(false), ms);
  }

  const can = () =>
    canApprove(
      {
        open: !state.closed,
        draft: state.draft,
        quote: state.quote,
        quoting: state.quoting || inFlight,
        approving: state.approving || state.declining,
        approved: state.job !== null,
      },
      now(),
    );

  return {
    get: () => state,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },

    /** Any edit re-prices after a pause; reverting to the quoted inputs needs no new quote. */
    edit(patch: Partial<ImageDraft>) {
      if (state.closed || state.approving || state.declining || state.job) return;
      let draft: ImageDraft = { ...state.draft, ...patch };
      if (patch.model && patch.model !== state.draft.model) {
        const caps = deps.models().find((m) => m.key === patch.model)?.capabilities;
        if (caps) draft = fitToModel(draft, caps);
      }
      const matches = sameDraft(draft, state.quote.draft);
      set({ draft, quoting: inFlight || !matches, quoteError: null, priceChanged: false });
      if (matches && !inFlight) {
        if (timer !== null) clearTimer(timer);
        timer = null;
        return;
      }
      if (!inFlight) schedule();
    },

    /** Prices the shown draft again now, e.g. after it expired or a re-quote failed. */
    refresh() {
      if (timer !== null) clearTimer(timer);
      void requote(true);
    },

    canApprove: can,

    async approve() {
      if (!can()) return;
      const quoteId = state.quote.quoteId;
      const key = approvalKeys.get(quoteId) ?? newKey();
      approvalKeys.set(quoteId, key);
      set({ approving: true, approveError: null, priceChanged: false });
      try {
        const job = await deps.api.createImageGeneration(
          deps.chatId,
          { proposalId: deps.proposal.proposalId, quoteId, applyOnSuccess: false },
          key,
        );
        set({ approving: false, job });
      } catch (err) {
        if (staleQuoteReason(err)) {
          // Never approve the new price on the person's behalf: price it, then wait for a click.
          set({ approving: false, priceChanged: true });
          void requote(true);
          return;
        }
        if (proposalSettledReason(err) === "proposal_declined") {
          set({ approving: false, declined: true, closed: CLOSED_COPY });
          return;
        }
        if (err instanceof ApiRequestError && err.status === 409) {
          set({ approving: false, closed: messageOf(err, CLOSED_COPY) });
          return;
        }
        set({ approving: false, approveError: messageOf(err, "Couldn’t start the image.") });
      }
    },

    canDecline: () =>
      !state.closed && !state.approving && !state.declining && !state.declined && !state.job,

    /** Resolves `true` only for the click whose decline the server recorded. */
    async decline(reason: ImageDeclineReason): Promise<boolean> {
      if (state.closed || state.approving || state.declining || state.declined || state.job)
        return false;
      if (timer !== null) clearTimer(timer);
      timer = null;
      const key = declineKeys.get(reason) ?? newKey();
      declineKeys.set(reason, key);
      set({ declining: true, declineError: null });
      try {
        const res = await deps.api.declineImageGeneration(deps.proposal.proposalId, reason, key);
        const declined = res.status === "declined";
        set({ declining: false, declined, closed: CLOSED_COPY });
        return declined;
      } catch (err) {
        if (proposalSettledReason(err) === "proposal_approved") {
          set({ declining: false, closed: "This image was already approved." });
          return false;
        }
        set({ declining: false, declineError: messageOf(err, "Couldn’t skip the image.") });
        return false;
      }
    },

    dispose() {
      disposed = true;
      if (timer !== null) clearTimer(timer);
      listeners.clear();
    },
  };
}

export type ProposalController = ReturnType<typeof createProposalController>;
