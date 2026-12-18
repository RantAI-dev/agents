// What an image proposal card shows, what its quote prices, and whether the two still agree.
// Pure: the controller and the card both read these rules, so the guard is the same in both.

import type {
  ImageCapabilitiesDto,
  ImageModelDto,
  ImageProposalDto,
  ImageQuoteDto,
  ImageSettingsDto,
  RequoteImageGenerationRequest,
} from "@rantai/api-client";

/** The editable inputs of a proposal. A quote prices exactly one draft. */
export interface ImageDraft {
  prompt: string;
  aspectRatio: string;
  model: string;
  settings: ImageSettingsDto;
}

export interface ImageQuote {
  quoteId: string;
  maxCredits: number;
  expiresAt: string;
  /** The draft as the server resolved and priced it. */
  draft: ImageDraft;
}

const SETTING_KEYS = ["size", "background", "seed", "negativePrompt"] as const;

/** Drops unset settings so `{seed: null}` and `{}` read as the same draft. */
export function compactSettings(settings: ImageSettingsDto): ImageSettingsDto {
  const out: ImageSettingsDto = {};
  for (const key of SETTING_KEYS) {
    const value = settings[key];
    if (value === null || value === undefined || value === "") continue;
    if (key === "seed") out.seed = value as number;
    else out[key] = value as string;
  }
  return out;
}

/** A stable identity for a draft: equal keys mean the same priced inputs. */
export function draftKey(d: ImageDraft): string {
  const s = compactSettings(d.settings);
  return JSON.stringify([
    d.prompt.trim(),
    d.aspectRatio,
    d.model,
    s.size ?? null,
    s.background ?? null,
    s.seed ?? null,
    s.negativePrompt ?? null,
  ]);
}

export function sameDraft(a: ImageDraft, b: ImageDraft): boolean {
  return draftKey(a) === draftKey(b);
}

export function quoteFromProposal(p: ImageProposalDto): ImageQuote {
  return {
    quoteId: p.quoteId,
    maxCredits: p.maxCredits,
    expiresAt: p.quoteExpiresAt,
    draft: {
      prompt: p.prompt,
      aspectRatio: p.aspectRatio,
      model: p.model,
      settings: compactSettings(p.settings),
    },
  };
}

export function quoteFromResponse(r: ImageQuoteDto): ImageQuote {
  return {
    quoteId: r.quoteId,
    maxCredits: r.maxCredits,
    expiresAt: r.expiresAt,
    draft: {
      prompt: r.prompt,
      aspectRatio: r.aspectRatio,
      model: r.model,
      settings: compactSettings(r.settings),
    },
  };
}

/** The whole draft, so the server never merges an edit onto inputs the card no longer shows. */
export function requoteBody(d: ImageDraft): RequoteImageGenerationRequest {
  return {
    prompt: d.prompt.trim(),
    aspectRatio: d.aspectRatio,
    model: d.model,
    settings: compactSettings(d.settings),
  };
}

/**
 * Switching model keeps only what the new model supports: an aspect ratio, size or background it
 * lacks falls back to its first offer, and a seed or negative prompt it ignores is dropped.
 */
export function fitToModel(d: ImageDraft, caps: ImageCapabilitiesDto): ImageDraft {
  const s = compactSettings(d.settings);
  const next: ImageSettingsDto = {};
  if (s.size && caps.sizeTiers.includes(s.size)) next.size = s.size;
  if (s.background === "transparent" && caps.supportsTransparentBackground)
    next.background = "transparent";
  if (s.seed !== undefined && s.seed !== null && caps.supportsSeed) next.seed = s.seed;
  if (s.negativePrompt && caps.supportsNegativePrompt) next.negativePrompt = s.negativePrompt;
  const aspectRatio =
    caps.aspectRatios.length === 0 || caps.aspectRatios.includes(d.aspectRatio)
      ? d.aspectRatio
      : (caps.aspectRatios[0] ?? d.aspectRatio);
  return { ...d, aspectRatio, settings: next };
}

export function isExpired(quote: ImageQuote, now: number): boolean {
  const at = Date.parse(quote.expiresAt);
  return Number.isFinite(at) && at <= now;
}

/** What the controller knows when someone presses Generate. */
export interface ApprovalGate {
  open: boolean;
  draft: ImageDraft;
  quote: ImageQuote;
  /** A re-quote is waiting on its debounce or on the server. */
  quoting: boolean;
  approving: boolean;
  approved: boolean;
}

/**
 * Generate is allowed only for the quote the card is showing: same inputs, still valid, nothing
 * being re-priced and nothing already sent.
 */
export function canApprove(g: ApprovalGate, now: number): boolean {
  return (
    g.open &&
    !g.quoting &&
    !g.approving &&
    !g.approved &&
    g.draft.prompt.trim() !== "" &&
    sameDraft(g.draft, g.quote.draft) &&
    !isExpired(g.quote, now)
  );
}

/** Picker rows: enabled models only, each with its strength note and relative cost. */
export function pickerOptions(models: readonly ImageModelDto[]) {
  return models.map((m) => ({
    value: m.key,
    label: m.displayName,
    hint: `${costTierLabel(m.costTier)} · ${m.strengthNote}`,
  }));
}

export function modelLabel(models: readonly ImageModelDto[], key: string): string {
  return models.find((m) => m.key === key)?.displayName ?? key;
}

const TIER_COPY: Record<string, string> = {
  low: "Low cost",
  medium: "Medium cost",
  high: "High cost",
};

export function costTierLabel(tier: string): string {
  return TIER_COPY[tier] ?? tier;
}

export function creditsLabel(n: number): string {
  return `${n.toLocaleString("en-US")} ${n === 1 ? "credit" : "credits"}`;
}

/** A declined proposal reads the same live and after a reload. */
export const DECLINED_COPY = "Declined. Nothing was generated.";
