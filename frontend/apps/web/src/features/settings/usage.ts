// Usage pane: the 30-day summary from `GET /v1/usage/summary`, shaped for display.

import type { ModelUsageRow, UsageSummaryDto } from "@rantai/api-client";
import { MODEL_OPTIONS } from "../workspace/data";

export function formatCount(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(n >= 10_000_000 ? 0 : 1)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(n >= 10_000 ? 0 : 1)}K`;
  return String(n);
}

/** Cost arrives in micro-USD; sub-cent totals still show as non-zero. */
export function formatCost(microUsd: number): string {
  const usd = microUsd / 1_000_000;
  if (usd > 0 && usd < 0.01) return "<$0.01";
  return `$${usd.toFixed(2)}`;
}

export function modelName(id: string): string {
  return MODEL_OPTIONS.find((m) => m.id === id)?.label ?? id;
}

export interface ModelShare {
  model: string;
  label: string;
  requests: number;
  tokens: number;
  cost: string;
  /** Share of all tokens in the window, 0–100, rounded. */
  percent: number;
}

export function modelShares(summary: UsageSummaryDto): ModelShare[] {
  const total = summary.totalInputTokens + summary.totalOutputTokens;
  const tokens = (r: ModelUsageRow) => r.inputTokens + r.outputTokens;
  return [...summary.byModel]
    .sort((a, b) => tokens(b) - tokens(a))
    .map((r) => ({
      model: r.model,
      label: modelName(r.model),
      requests: r.requests,
      tokens: tokens(r),
      cost: formatCost(r.costMicroUsd),
      percent: total > 0 ? Math.round((tokens(r) / total) * 100) : 0,
    }));
}

/** Usage KPI tiles, shared by Settings → Usage and the admin Overview. */
export function usageKpis(summary: UsageSummaryDto): Array<{ label: string; value: string }> {
  return [
    { label: "Requests", value: formatCount(summary.totalRequests) },
    { label: "Input tokens", value: formatCount(summary.totalInputTokens) },
    { label: "Output tokens", value: formatCount(summary.totalOutputTokens) },
    { label: "Estimated cost", value: formatCost(summary.totalCostMicroUsd) },
  ];
}
