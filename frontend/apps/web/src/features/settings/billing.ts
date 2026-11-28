import type {
  BillingPlanDto,
  CheckoutRequest,
  CheckoutResponse,
  CreditsResponse,
  Money,
} from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";

const IDR = new Intl.NumberFormat("id-ID", { maximumFractionDigits: 0 });
const COUNT = new Intl.NumberFormat("en-US");

/** Whole-rupiah money (`{ amount: 199000, currency: "IDR" }`) as `Rp 199.000`. */
export function formatMoney(money: Money): string {
  return money.currency === "IDR"
    ? `Rp ${IDR.format(money.amount)}`
    : `${money.currency} ${COUNT.format(money.amount)}`;
}

export function formatCredits(n: number): string {
  return COUNT.format(n);
}

const TIER_LABEL: Record<BillingPlanDto["tier"], string> = {
  free: "Free",
  lite: "Lite",
  pro: "Pro",
  team: "Team",
  max: "Max",
};

export function tierLabel(tier: BillingPlanDto["tier"]): string {
  return TIER_LABEL[tier];
}

export function planSummary(plan: BillingPlanDto): string {
  const price = plan.price.amount === 0 ? "Free" : `${formatMoney(plan.price)} / month`;
  const seat = plan.isPerSeat ? " per seat" : "";
  return `${price}${seat} · ${formatCredits(plan.frontierCredits)} credits each month`;
}

export interface CreditBreakdown {
  total: string;
  detail: string;
}

export function creditBreakdown(c: CreditsResponse): CreditBreakdown {
  const parts = [`${formatCredits(c.includedRemaining)} included`];
  if (c.pooledRemaining > 0) parts.push(`${formatCredits(c.pooledRemaining)} team pool`);
  parts.push(`${formatCredits(c.topupRemaining)} extra`);
  return { total: `${formatCredits(c.totalRemaining)} credits left`, detail: parts.join(" · ") };
}

/** Each click gets its own key; a retried request with the same key is deduplicated server-side. */
export function startCheckout(
  api: RantaiApi,
  request: CheckoutRequest,
  idempotencyKey: string = globalThis.crypto.randomUUID(),
): Promise<CheckoutResponse> {
  return api.createCheckout(request, idempotencyKey);
}
