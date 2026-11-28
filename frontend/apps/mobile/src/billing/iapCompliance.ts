//! Store billing rules. The iOS app never offers Midtrans credit top-up or any external purchase
//! path (Apple App Review 3.1.1); balance and plan status stay visible read-only. On-Premise runs
//! `NoopBilling`, so no purchase surface exists on any platform there.

export type MobilePlatform = "ios" | "android";
export type Edition = "cloud" | "onprem";

export interface BillingVisibility {
  readonly showCreditBalance: boolean;
  readonly showPlanStatus: boolean;
  readonly showTopUpPurchase: boolean;
  readonly showMidtransCheckout: boolean;
  /** Even a "manage on the web" link counts as steering on iOS, so it is hidden too. */
  readonly showExternalPurchaseLink: boolean;
}

export function billingVisibility(platform: MobilePlatform, edition: Edition): BillingVisibility {
  const cloud = edition === "cloud";
  const purchasable = cloud && platform === "android";
  return Object.freeze({
    showCreditBalance: cloud,
    showPlanStatus: cloud,
    showTopUpPurchase: purchasable,
    showMidtransCheckout: purchasable,
    showExternalPurchaseLink: purchasable,
  });
}

const MIDTRANS_HOST_SUFFIXES = [".midtrans.com", ".veritrans.co.id"];
const MIDTRANS_HOSTS = new Set(["midtrans.com", "veritrans.co.id"]);

export function isMidtransCheckoutUrl(url: string): boolean {
  let host: string;
  try {
    host = new URL(url).hostname.toLowerCase();
  } catch {
    return false;
  }
  return MIDTRANS_HOSTS.has(host) || MIDTRANS_HOST_SUFFIXES.some((s) => host.endsWith(s));
}

/**
 * Defense in depth for deep links and in-app navigation: refuses to open a Midtrans checkout (or
 * the app's own top-up route) where purchasing is not allowed, even if a UI path slipped through.
 */
export function canOpenPurchaseTarget(
  target: string,
  platform: MobilePlatform,
  edition: Edition,
): boolean {
  const isPurchase = isMidtransCheckoutUrl(target) || /^\/billing\/top-?up(\/|$|\?)/.test(target);
  if (!isPurchase) return true;
  return billingVisibility(platform, edition).showMidtransCheckout;
}
