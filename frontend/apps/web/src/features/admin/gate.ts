// Who may open the admin console, and what the sidebar shows about the organization.

import type { CapabilitiesResponse, MeProfileDto, UsageSummaryDto } from "@rantai/api-client";
import type { Resource } from "../../lib/resource";
import { modelName } from "../settings/usage";
import { ADMIN_PERMISSIONS } from "./live";

export type AdminGate = "loading" | "denied" | "error" | "ok";

const ADMIN_PERMS: ReadonlySet<string> = new Set(Object.values(ADMIN_PERMISSIONS));

/**
 * Nothing admin is shown until capabilities answer: loading stays calm, a non-admin (no admin
 * permission and not flagged admin by `/v1/me`) or a 401/403 is denied, anything else is an error.
 */
export function adminGate(
  caps: Resource<CapabilitiesResponse>,
  me: MeProfileDto | null,
): AdminGate {
  if (caps.kind === "loading") return "loading";
  if (caps.kind === "error") {
    return caps.reason === "forbidden" || caps.reason === "signed-out" ? "denied" : "error";
  }
  if (me?.isAdmin) return "ok";
  return caps.data.permissions.some((p) => p === "*" || ADMIN_PERMS.has(p)) ? "ok" : "denied";
}

export function orgInitials(name: string): string {
  const words = name.trim().split(/\s+/).filter(Boolean);
  const letters =
    words.length > 1 ? `${words[0]?.[0] ?? ""}${words[1]?.[0] ?? ""}` : name.slice(0, 2);
  return letters.toUpperCase() || "—";
}

export function seatsLabel(count: number | null): string {
  if (count === null) return "";
  return `${count} ${count === 1 ? "person" : "people"}`;
}

const csvCell = (v: string | number) => {
  const s = String(v);
  return /[",\n]/.test(s) ? `"${s.replaceAll('"', '""')}"` : s;
};

/** Daily rows then per-model rows, cost in USD; one file an admin can open in a spreadsheet. */
export function usageCsv(summary: UsageSummaryDto): string {
  const usd = (micro: number) => (micro / 1_000_000).toFixed(4);
  const lines: (string | number)[][] = [
    ["section", "key", "requests", "input_tokens", "output_tokens", "cost_usd"],
    ...summary.byDay.map((d) => [
      "day",
      d.day,
      d.requests,
      d.inputTokens,
      d.outputTokens,
      usd(d.costMicroUsd),
    ]),
    ...summary.byModel.map((m) => [
      "model",
      modelName(m.model),
      m.requests,
      m.inputTokens,
      m.outputTokens,
      usd(m.costMicroUsd),
    ]),
    [
      "total",
      `${summary.windowDays}d`,
      summary.totalRequests,
      summary.totalInputTokens,
      summary.totalOutputTokens,
      usd(summary.totalCostMicroUsd),
    ],
  ];
  return `${lines.map((l) => l.map(csvCell).join(",")).join("\n")}\n`;
}

/** Hands the CSV to the browser as a download; a no-op outside a DOM. */
export function downloadCsv(filename: string, csv: string): void {
  if (typeof document === "undefined" || typeof URL.createObjectURL !== "function") return;
  const url = URL.createObjectURL(new Blob([csv], { type: "text/csv;charset=utf-8" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  a.click();
  URL.revokeObjectURL(url);
}
