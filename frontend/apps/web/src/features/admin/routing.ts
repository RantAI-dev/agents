// Pure rules behind Admin → AI policy → Agent routing: which router reads each message, and the
// decision-model picker. The server validates the choice again on save.
import type { DecisionModelOption, RouterEngine } from "@rantai/api-client";

/** The segmented control's value: `automatic` is the stored `engine: null`. */
export type EngineChoice = RouterEngine | "automatic";

export const ENGINE_LABEL: Record<RouterEngine, string> = {
  llm: "Language model",
  decision_model: "Decision model",
};

export function engineChoiceOf(engine: RouterEngine | null | undefined): EngineChoice {
  return engine ?? "automatic";
}

export function engineOf(choice: EngineChoice): RouterEngine | null {
  return choice === "automatic" ? null : choice;
}

/** The row hint: what the current choice does, and what Automatic resolves to on this server. */
export function engineHint(
  choice: EngineChoice,
  effective: RouterEngine,
  available: boolean,
): string {
  const missing = available ? "" : " Decision models aren't set up on this server.";
  if (choice === "automatic") {
    return `Uses the ${ENGINE_LABEL[effective].toLowerCase()} here.${missing}`;
  }
  if (choice === "llm") {
    return `Your workspace's fast chat model reads each message. Billed as chat usage.${missing}`;
  }
  return "A model built only for picking: faster and cheaper than a chat model.";
}

/** `$0.042 / 1M` for a priced model, `Free` for a free one, nothing when the price is unknown. */
export function priceHint(model: DecisionModelOption): string | undefined {
  if (model.free) return "Free";
  const price = model.promptPricePerMTok;
  if (!Number.isFinite(price) || price <= 0) return undefined;
  const shown = price >= 1 ? price.toFixed(2) : String(Number(price.toPrecision(2)));
  return `$${shown} / 1M`;
}

export interface ModelChoice {
  value: string;
  label: string;
  hint?: string;
}

/**
 * Picker options. `""` stands for "the platform default" (stored as `null`), and is always first
 * so a tenant can go back to it. A stored id the catalog no longer lists stays visible, so the
 * picker never shows a value it cannot name.
 */
export function decisionModelChoices(
  models: readonly DecisionModelOption[],
  defaultModel: string,
  current: string | null | undefined,
): ModelChoice[] {
  const byId = new Map(models.map((m) => [m.id, m]));
  const fallback = byId.get(defaultModel);
  const choices: ModelChoice[] = [
    {
      value: "",
      label: `Default · ${fallback?.name ?? defaultModel}`,
      ...hintOf(fallback),
    },
  ];
  const sorted = [...models].sort((a, b) => a.name.localeCompare(b.name));
  for (const model of sorted) {
    choices.push({ value: model.id, label: model.name, ...hintOf(model) });
  }
  if (current && !byId.has(current)) {
    choices.push({ value: current, label: current, hint: "No longer listed" });
  }
  return choices;
}

function hintOf(model: DecisionModelOption | undefined): { hint?: string } {
  const hint = model ? priceHint(model) : undefined;
  return hint ? { hint } : {};
}
