// Every write the image models admin card makes. Model flags go to the model's own route;
// caps, fallback order and default settings belong to the workspace and go to the settings route.

import type { AdminImageSettingsUpdate } from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";

export type AdminImageApi = Pick<
  RantaiApi,
  | "listAdminImageModels"
  | "updateAdminImageModel"
  | "getAdminImageSettings"
  | "updateAdminImageSettings"
>;

export type CapField = "perJobCreditCap" | "monthlyCreditCap";

/** The cap a box holds: digits only, and an empty box means no cap. */
export function capFromText(text: string): number | null {
  const digits = text.replace(/\D/g, "");
  return digits ? Number(digits) : null;
}

/**
 * The order after moving `key` to `position` (1-based), or out of it with `null`. Keys no longer
 * enabled are dropped, since the server refuses them. An empty order is sent as `null`.
 */
export function moveInFallback(
  order: readonly string[],
  key: string,
  position: number | null,
  enabled: readonly string[],
): string[] | null {
  const next = order.filter((k) => k !== key && enabled.includes(k));
  if (position !== null) next.splice(Math.max(0, position - 1), 0, key);
  return next.length > 0 ? next : null;
}

export function imageAdminWrites(api: AdminImageApi) {
  const settings = (body: AdminImageSettingsUpdate) => api.updateAdminImageSettings(body);
  return {
    /** A disabled model leaves the picker and the chat model's tool at once. */
    setEnabled: (key: string, isEnabled: boolean) => api.updateAdminImageModel(key, { isEnabled }),
    setDefault: (key: string) => api.updateAdminImageModel(key, { isDefault: true }),
    setCap: (field: CapField, value: number | null) => settings({ [field]: value }),
    setFallback: (order: string[] | null) => settings({ fallbackOrder: order }),
  };
}
