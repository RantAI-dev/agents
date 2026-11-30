import type { components } from "@rantai/contracts";

type Schemas = components["schemas"];

export type ProjectPage = Schemas["ProjectPage"];
export type ProjectDto = Schemas["ProjectDto"];
export type ProjectDetailDto = Schemas["ProjectDetailDto"];
export type CreateProjectRequest = Schemas["CreateProjectRequest"];
export type UpdateProjectRequest = Schemas["UpdateProjectRequest"];
export type ProjectGrantDto = Schemas["ProjectGrantDto"];
export type ProjectGrantsResponse = Schemas["ProjectGrantsResponse"];
export type UpsertProjectGrantRequest = Schemas["UpsertProjectGrantRequest"];
export type ProjectShareDirectoryEntryDto = Schemas["ProjectShareDirectoryEntryDto"];
export type ProjectShareDirectoryResponse = Schemas["ProjectShareDirectoryResponse"];
export type ProjectFileDto = Schemas["ProjectFileDto"];
export type ProjectFilesResponse = Schemas["ProjectFilesResponse"];
export type UploadProjectFileRequest = Schemas["UploadProjectFileRequest"];
export type CreateProjectTextRequest = Schemas["CreateProjectTextRequest"];
export type ProjectKbDto = Schemas["ProjectKbDto"];
export type ProjectKbsResponse = Schemas["ProjectKbsResponse"];
export type LinkProjectKbRequest = Schemas["LinkProjectKbRequest"];
export type MoveChatProjectRequest = Schemas["MoveChatProjectRequest"];
