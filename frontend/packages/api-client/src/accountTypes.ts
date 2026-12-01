import type { components } from "@rantai/contracts";

type Schemas = components["schemas"];

export type ChangePasswordRequest = Schemas["ChangePasswordRequest"];
export type ChangePasswordResponse = Schemas["ChangePasswordResponse"];
export type ApiKeyDto = Schemas["ApiKeyDto"];
export type ApiKeysResponse = Schemas["ApiKeysResponse"];
export type CreateApiKeyRequest = Schemas["CreateApiKeyRequest"];
export type ApiKeyCreatedResponse = Schemas["ApiKeyCreatedResponse"];
export type MfaStatusDto = Schemas["MfaStatusDto"];
export type MfaEnrollResponse = Schemas["MfaEnrollResponse"];
export type MfaVerifyRequest = Schemas["MfaVerifyRequest"];
export type MfaVerifyResponse = Schemas["MfaVerifyResponse"];
export type MfaDisableRequest = Schemas["MfaDisableRequest"];
export type LinkedSocialAccountDto = Schemas["LinkedSocialAccountDto"];
export type LinkedAccountsResponse = Schemas["LinkedAccountsResponse"];
export type DataExportDto = Schemas["DataExportDto"];
export type DataExportsResponse = Schemas["DataExportsResponse"];
export type GovernancePolicyDto = Schemas["GovernancePolicyDto"];
export type UpdateGovernanceRequest = Schemas["UpdateGovernanceRequest"];
export type ConsentEventDto = Schemas["ConsentEventDto"];
export type ConsentHistoryResponse = Schemas["ConsentHistoryResponse"];
export type SubscriptionDto = Schemas["SubscriptionDto"];
export type InvoiceDto = Schemas["InvoiceDto"];
export type InvoicesResponse = Schemas["InvoicesResponse"];
export type MemoryCommandPreviewRequest = Schemas["MemoryCommandPreviewRequest"];
export type MemoryCommandPreviewResponse = Schemas["MemoryCommandPreviewResponse"];
