import type { components } from "@rantai/contracts";

type Schemas = components["schemas"];

export type KbDto = Schemas["KbDto"];
export type KbPage = Schemas["KbPage"];
export type CreateKbRequest = Schemas["CreateKbRequest"];
export type KbCapabilitiesDto = Schemas["KbCapabilitiesDto"];
export type KbDocumentDto = Schemas["KbDocumentDto"];
export type KbDocumentDetailDto = Schemas["KbDocumentDetailDto"];
export type KbDocumentsPage = Schemas["KbDocumentsPage"];
export type CreateKbDocumentRequest = Schemas["CreateKbDocumentRequest"];
export type UploadKbFileRequest = Schemas["UploadKbFileRequest"];
export type KbJobDto = Schemas["KbJobDto"];
export type KbRetryJobResponse = Schemas["KbRetryJobResponse"];
export type RemoteStructureResponse = Schemas["RemoteStructureResponse"];
export type RemoteSectionDto = Schemas["RemoteSectionDto"];
export type RemoteContentResponse = Schemas["RemoteContentResponse"];
export type RemoteTableDto = Schemas["RemoteTableDto"];
export type KbTablesResponse = Schemas["KbTablesResponse"];
export type KbTableQueryRequest = Schemas["KbTableQueryRequest"];
export type RemoteTableQueryResult = Schemas["RemoteTableQueryResult"];
export type RemoteConfidenceDto = Schemas["RemoteConfidenceDto"];
export type RemoteMultiVersionWarningDto = Schemas["RemoteMultiVersionWarningDto"];
export type KbSearchRequest = Schemas["KbSearchRequest"];
export type KbSearchResponse = Schemas["KbSearchResponse"];
