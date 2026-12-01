import type { paths } from "@rantai/contracts";
import type createClient from "openapi-fetch";
import type * as AccountTypes from "./accountTypes";

type OpenApiClient = ReturnType<typeof createClient<paths>>;

interface FetchResult<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

export interface UsageQueryOptions {
  days?: number;
  scope?: "workspace" | "me";
}

export function createAccountMethods(
  client: OpenApiClient,
  unwrap: <T>(call: Promise<FetchResult<T>>) => Promise<T>,
  unwrapEmpty: (call: Promise<FetchResult<unknown>>) => Promise<void>,
  rawText: (path: string, init?: RequestInit) => Promise<string>,
  joinUrl: (path: string) => string,
) {
  return {
    changePassword: (body: AccountTypes.ChangePasswordRequest) =>
      unwrap(client.POST("/v1/me/password", { body })),
    listApiKeys: () => unwrap(client.GET("/v1/me/api-keys")),
    createApiKey: (body: AccountTypes.CreateApiKeyRequest) =>
      unwrap(client.POST("/v1/me/api-keys", { body })),
    revokeApiKey: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/me/api-keys/{id}", { params: { path: { id } } })),
    getMfaStatus: () => unwrap(client.GET("/v1/me/mfa")),
    enrollTotpMfa: () => unwrap(client.POST("/v1/me/mfa/totp/enroll")),
    verifyTotpMfa: (body: AccountTypes.MfaVerifyRequest) =>
      unwrap(client.POST("/v1/me/mfa/totp/verify", { body })),
    disableMfa: (body: AccountTypes.MfaDisableRequest = {}) =>
      unwrapEmpty(client.DELETE("/v1/me/mfa", { body })),
    listLinkedAccounts: () => unwrap(client.GET("/v1/me/linked-accounts")),
    unlinkSocialAccount: (provider: string) =>
      unwrapEmpty(
        client.DELETE("/v1/me/linked-accounts/{provider}", { params: { path: { provider } } }),
      ),
    listDataExports: () => unwrap(client.GET("/v1/me/exports")),
    createDataExport: () => unwrap(client.POST("/v1/me/exports")),
    dataExportDownloadUrl: (id: string) =>
      joinUrl(`/v1/me/exports/${encodeURIComponent(id)}/download`),
    getGovernancePolicy: () => unwrap(client.GET("/v1/me/governance")),
    updateGovernancePolicy: (body: AccountTypes.UpdateGovernanceRequest) =>
      unwrap(client.PATCH("/v1/me/governance", { body })),
    listConsentHistory: () => unwrap(client.GET("/v1/me/consent-history")),
    getBillingSubscription: () => unwrap(client.GET("/v1/billing/subscription")),
    listBillingInvoices: () => unwrap(client.GET("/v1/billing/invoices")),
    billingInvoiceReceiptUrl: (id: string) =>
      joinUrl(`/v1/billing/invoices/${encodeURIComponent(id)}/receipt`),
    previewMemoryCommand: (body: AccountTypes.MemoryCommandPreviewRequest) =>
      unwrap(client.POST("/v1/memories/command-preview", { body })),
    getUsageSummary: (opts?: UsageQueryOptions) =>
      unwrap(
        client.GET("/v1/usage/summary", {
          params: {
            query: {
              ...(opts?.days ? { days: opts.days } : {}),
              ...(opts?.scope ? { scope: opts.scope } : {}),
            },
          },
        }),
      ),
    exportUsageCsv: (opts?: UsageQueryOptions) => {
      const params = new URLSearchParams();
      if (opts?.days) params.set("days", String(opts.days));
      if (opts?.scope) params.set("scope", opts.scope);
      const qs = params.toString();
      return rawText(qs ? `/v1/usage/export.csv?${qs}` : "/v1/usage/export.csv");
    },
  };
}
