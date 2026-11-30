import type { components } from "@rantai/contracts";

type Schemas = components["schemas"];

export type PrismDto = Schemas["PrismDto"];
export type PrismDetailDto = Schemas["PrismDetailDto"];
export type PrismVersionDto = Schemas["PrismVersionDto"];
export type PrismKind = Schemas["PrismKind"];
export type PrismsPage = Schemas["PrismsPage"];
export type CreatePrismRequest = Schemas["CreatePrismRequest"];
export type CreatePrismVersionRequest = Schemas["CreatePrismVersionRequest"];
export type DuplicatePrismRequest = Schemas["DuplicatePrismRequest"];
export type ChatPrismRegistryDto = Schemas["ChatPrismRegistryDto"];
export type UpsertChatPrismOccurrenceRequest = Schemas["UpsertChatPrismOccurrenceRequest"];
export type CreatePublicLinkRequest = Schemas["CreatePublicLinkRequest"];
export type PublicLinkResponse = Schemas["PublicLinkResponse"];
export type PreviewUrlRequest = Schemas["PreviewUrlRequest"];
export type PreviewUrlResponse = Schemas["PreviewUrlResponse"];
export type CodeLanguage = Schemas["CodeLanguage"];
export type RunPrismCodeRequest = Schemas["RunPrismCodeRequest"];
export type PrismRunOutputDto = Schemas["PrismRunOutputDto"];
export type RunPrismCodeResponse = Schemas["RunPrismCodeResponse"];
export type SandboxRuntimeStatus = Schemas["SandboxRuntimeStatus"];
export type PrismGrantDto = Schemas["PrismGrantDto"];
export type PrismGrantsResponse = Schemas["PrismGrantsResponse"];
export type UpsertPrismGrantRequest = Schemas["UpsertPrismGrantRequest"];
export type ShareDirectoryEntryDto = Schemas["ShareDirectoryEntryDto"];
export type ShareDirectoryResponse = Schemas["ShareDirectoryResponse"];
