// Design systems: named token sets plus Markdown rules that Prisms are generated against.

import type { DesignSystemDto, RantaiApi } from "@rantai/api-client";

export const STARTER_TOKENS = `{
  "color": { "accent": "#2f6bff", "text": "#0f172a", "background": "#ffffff" },
  "typography": { "displayFont": "Inter", "bodyFont": "Inter" },
  "radius": { "card": "12px" }
}`;

export interface DesignSystemDraft {
  name: string;
  tokens: string;
  rules: string;
}

export const EMPTY_DESIGN_SYSTEM: DesignSystemDraft = {
  name: "",
  tokens: STARTER_TOKENS,
  rules: "",
};

/** Tokens must be a JSON object; arrays and scalars are rejected before any request. */
export function parseTokens(text: string): Record<string, unknown> | null {
  try {
    const value: unknown = JSON.parse(text.trim() || "{}");
    return value !== null && typeof value === "object" && !Array.isArray(value)
      ? (value as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

/** Top-level token groups and how many leaf values each holds, for the card summary. */
export function tokenSummary(tokens: unknown): string[] {
  if (tokens === null || typeof tokens !== "object" || Array.isArray(tokens)) return [];
  return Object.entries(tokens as Record<string, unknown>).map(([group, value]) => {
    const n = value !== null && typeof value === "object" ? Object.keys(value).length : 1;
    return `${group} ${n}`;
  });
}

/** Hex colours found anywhere in the tokens, for swatches; capped so a big palette stays tidy. */
export function tokenSwatches(tokens: unknown, max = 6): string[] {
  const out: string[] = [];
  const walk = (v: unknown) => {
    if (out.length >= max) return;
    if (typeof v === "string" && /^#[0-9a-f]{3,8}$/i.test(v)) out.push(v);
    else if (v !== null && typeof v === "object") for (const x of Object.values(v)) walk(x);
  };
  walk(tokens);
  return out;
}

export async function loadDesignSystems(api: RantaiApi): Promise<DesignSystemDto[]> {
  return (await api.listDesignSystems()).data;
}

export async function createDesignSystemFrom(
  api: RantaiApi,
  list: readonly DesignSystemDto[],
  draft: DesignSystemDraft,
): Promise<DesignSystemDto[] | null> {
  const name = draft.name.trim();
  const tokensJson = parseTokens(draft.tokens);
  if (!name || !tokensJson) return null;
  const rules = draft.rules.trim();
  const created = await api.createDesignSystem({
    name,
    tokensJson,
    ...(rules ? { designRulesMd: rules } : {}),
  });
  return [created, ...list.filter((d) => d.id !== created.id)];
}

export async function removeDesignSystem(
  api: RantaiApi,
  list: readonly DesignSystemDto[],
  id: string,
): Promise<DesignSystemDto[]> {
  await api.deleteDesignSystem(id);
  return list.filter((d) => d.id !== id);
}
