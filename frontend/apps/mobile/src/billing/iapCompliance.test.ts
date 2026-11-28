import { describe, expect, test } from "bun:test";
import { billingVisibility, canOpenPurchaseTarget, isMidtransCheckoutUrl } from "./iapCompliance";

describe("billingVisibility", () => {
  test("iOS hides Midtrans checkout but keeps balance and plan read-only", () => {
    expect(billingVisibility("ios", "cloud")).toEqual({
      showCreditBalance: true,
      showPlanStatus: true,
      showTopUpPurchase: false,
      showMidtransCheckout: false,
      showExternalPurchaseLink: false,
    });
  });

  test("Android on Cloud may show top-up", () => {
    const v = billingVisibility("android", "cloud");
    expect(v.showTopUpPurchase).toBe(true);
    expect(v.showMidtransCheckout).toBe(true);
  });

  test("On-Premise has no billing surface on any platform", () => {
    for (const platform of ["ios", "android"] as const) {
      const v = billingVisibility(platform, "onprem");
      expect(Object.values(v).every((x) => x === false)).toBe(true);
    }
  });
});

describe("canOpenPurchaseTarget", () => {
  test("iOS refuses Midtrans and top-up routes, allows everything else", () => {
    expect(
      canOpenPurchaseTarget("https://app.midtrans.com/snap/v4/redirection/x", "ios", "cloud"),
    ).toBe(false);
    expect(canOpenPurchaseTarget("https://app.sandbox.midtrans.com/snap/x", "ios", "cloud")).toBe(
      false,
    );
    expect(canOpenPurchaseTarget("/billing/top-up", "ios", "cloud")).toBe(false);
    expect(canOpenPurchaseTarget("/billing/topup?amount=1", "ios", "cloud")).toBe(false);
    expect(canOpenPurchaseTarget("/billing", "ios", "cloud")).toBe(true);
    expect(canOpenPurchaseTarget("https://app.midtrans.com/snap/x", "android", "cloud")).toBe(true);
  });

  test("Midtrans host matching is suffix-exact", () => {
    expect(isMidtransCheckoutUrl("https://midtrans.com")).toBe(true);
    expect(isMidtransCheckoutUrl("https://notmidtrans.com")).toBe(false);
    expect(isMidtransCheckoutUrl("https://midtrans.com.evil.io")).toBe(false);
    expect(isMidtransCheckoutUrl("nonsense")).toBe(false);
  });
});
