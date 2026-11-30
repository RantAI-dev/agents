import type { paths } from "@rantai/contracts";
import type createClient from "openapi-fetch";
import type * as ProjectTypes from "./projectTypes";

type OpenApiClient = ReturnType<typeof createClient<paths>>;

interface FetchResult<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

export function createProjectMethods(
  client: OpenApiClient,
  unwrap: <T>(call: Promise<FetchResult<T>>) => Promise<T>,
  unwrapEmpty: (call: Promise<FetchResult<unknown>>) => Promise<void>,
  pageQuery: (cursor?: string) => { cursor?: string },
  joinUrl: (path: string) => string,
) {
  return {
    listProjects: (cursor?: string) =>
      unwrap(client.GET("/v1/projects", { params: { query: pageQuery(cursor) } })),
    getProject: (id: string) =>
      unwrap(client.GET("/v1/projects/{id}", { params: { path: { id } } })),
    createProject: (body: ProjectTypes.CreateProjectRequest) =>
      unwrap(client.POST("/v1/projects", { body })),
    updateProject: (id: string, body: ProjectTypes.UpdateProjectRequest) =>
      unwrap(client.PATCH("/v1/projects/{id}", { params: { path: { id } }, body })),
    deleteProject: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/projects/{id}", { params: { path: { id } } })),
    listProjectShareDirectory: (id: string) =>
      unwrap(client.GET("/v1/projects/{id}/share-directory", { params: { path: { id } } })),
    listProjectGrants: (id: string) =>
      unwrap(client.GET("/v1/projects/{id}/grants", { params: { path: { id } } })),
    upsertProjectGrant: (id: string, body: ProjectTypes.UpsertProjectGrantRequest) =>
      unwrap(client.POST("/v1/projects/{id}/grants", { params: { path: { id } }, body })),
    deleteProjectGrant: (id: string, principalId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/projects/{id}/grants/{principal_id}", {
          params: { path: { id, principal_id: principalId } },
        }),
      ),
    listProjectFiles: (id: string) =>
      unwrap(client.GET("/v1/projects/{id}/files", { params: { path: { id } } })),
    uploadProjectFile: (id: string, body: ProjectTypes.UploadProjectFileRequest) =>
      unwrap(client.POST("/v1/projects/{id}/files", { params: { path: { id } }, body })),
    createProjectText: (id: string, body: ProjectTypes.CreateProjectTextRequest) =>
      unwrap(client.POST("/v1/projects/{id}/texts", { params: { path: { id } }, body })),
    deleteProjectFile: (id: string, fileId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/projects/{id}/files/{file_id}", {
          params: { path: { id, file_id: fileId } },
        }),
      ),
    projectFileContentUrl: (id: string, fileId: string) =>
      joinUrl(`/v1/projects/${encodeURIComponent(id)}/files/${encodeURIComponent(fileId)}/content`),
    listProjectKbs: (id: string) =>
      unwrap(client.GET("/v1/projects/{id}/kbs", { params: { path: { id } } })),
    linkProjectKb: (id: string, body: ProjectTypes.LinkProjectKbRequest) =>
      unwrap(client.POST("/v1/projects/{id}/kbs", { params: { path: { id } }, body })),
    unlinkProjectKb: (id: string, kbId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/projects/{id}/kbs/{kb_id}", {
          params: { path: { id, kb_id: kbId } },
        }),
      ),
    moveChatProject: (chatId: string, projectId: string | null) =>
      unwrap(
        client.PUT("/v1/chats/{id}/project", {
          params: { path: { id: chatId } },
          body: { projectId },
        }),
      ),
  };
}
