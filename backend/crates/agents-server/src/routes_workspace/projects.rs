//! Project CRUD routes (Slice P2-B).

use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::common::{
    ApiResult, CreateProjectRequest, PageQuery, ProjectDto, ProjectPage, ProjectRow,
    UpdateProjectRequest, internal, next_cursor, page_limit, project_dto,
};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authorize, resource_request, tenant_tx};

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_projects))
        .routes(routes!(create_project))
        .routes(routes!(delete_project))
        .routes(routes!(update_project))
}

// ---------------------------------------------------------------------------
// Projects
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/v1/projects",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("limit" = Option<i64>, Query, description = "Page size (1-100)"),
        ("cursor" = Option<Uuid>, Query, description = "Last project id from the previous page")
    ),
    responses(
        (status = 200, description = "Non-deleted projects in the caller's tenant", body = ProjectPage),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_projects(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = crate::routes::authenticate(&state, &method, &uri, &headers).await?;
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::Unavailable));
        };
        let mut tx = pool
            .begin_tenant(principal.tenant_id, Some(principal.user_id))
            .await
            .map_err(|_| internal())?;
        let rows = sqlx::query_as::<_, ProjectRow>(
            "SELECT p.id, p.owner_user_id, p.name, p.description, p.instructions, p.created_at, p.updated_at FROM projects p \
             WHERE p.deleted_at IS NULL \
               AND (p.owner_user_id = $3 OR EXISTS ( \
                 SELECT 1 FROM resource_grants g \
                 WHERE g.tenant_id = p.tenant_id \
                   AND g.resource_kind = 'project' \
                   AND g.resource_id = p.id \
                   AND ((g.principal_kind = 'user' AND g.principal_id = $3) \
                        OR g.principal_kind = 'tenant'))) \
               AND ($1::uuid IS NULL OR p.id < $1::uuid) \
             ORDER BY p.id DESC LIMIT $2",
        )
        .bind(query.cursor)
        .bind(page_limit(query.limit))
        .bind(principal.user_id.as_uuid())
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let cursor = next_cursor(&rows, |row| row.0, page_limit(query.limit));
        let viewer = principal.user_id.as_uuid();
        let data = rows
            .into_iter()
            .map(|row| project_dto(row, viewer))
            .collect();
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(ProjectPage {
            data,
            next_cursor: cursor,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post,
    path = "/v1/projects",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateProjectRequest,
    responses(
        (status = 201, description = "Created project with an Admin resource grant for the creator", body = ProjectDto),
        (status = 400, description = "Invalid project name"),
        (status = 401, description = "Authentication required")
    )
)]
async fn create_project(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateProjectRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = crate::routes::authenticate(&state, &method, &uri, &headers).await?;
        let name = body.name.trim();
        if name.is_empty() || name.len() > 200 {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::Unavailable));
        };
        let mut tx = pool
            .begin_tenant(principal.tenant_id, Some(principal.user_id))
            .await
            .map_err(|_| internal())?;
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO projects (id, tenant_id, owner_user_id, name, description, instructions) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(name)
        .bind(body.description.unwrap_or_default())
        .bind(body.instructions.unwrap_or_default())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        RbacStore::upsert_resource_grant(
            &mut tx,
            "project",
            id,
            PrincipalKind::User,
            principal.user_id.as_uuid(),
            AccessLevel::Admin,
        )
        .await
        .map_err(|_| internal())?;
        let row = sqlx::query_as::<_, ProjectRow>(
            "SELECT id, owner_user_id, name, description, instructions, created_at, updated_at FROM projects WHERE id = $1",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((
            axum::http::StatusCode::CREATED,
            Json(project_dto(row, principal.user_id.as_uuid())),
        )
            .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete,
    path = "/v1/projects/{id}",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Project UUID v7")),
    responses(
        (status = 204, description = "Project soft-deleted"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Project not found")
    )
)]
async fn delete_project(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = crate::routes::authenticate(&state, &method, &uri, &headers).await?;
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::Unavailable));
        };
        let mut tx = pool
            .begin_tenant(principal.tenant_id, Some(principal.user_id))
            .await
            .map_err(|_| internal())?;
        let affected = sqlx::query(
            "UPDATE projects p SET deleted_at = now(), updated_at = now() \
             WHERE p.id = $1 AND p.deleted_at IS NULL \
               AND (p.owner_user_id = $2 OR EXISTS ( \
                 SELECT 1 FROM resource_grants g \
                 WHERE g.tenant_id = p.tenant_id \
                   AND g.resource_kind = 'project' \
                   AND g.resource_id = p.id \
                   AND g.principal_kind = 'user' \
                   AND g.principal_id = $2 \
                   AND g.access_level = 'admin'))",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?
        .rows_affected();
        if affected == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(axum::http::StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    patch, path = "/v1/projects/{id}", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpdateProjectRequest,
    responses((status = 200, description = "Updated project", body = ProjectDto),
              (status = 400, description = "Invalid project name"),
              (status = 404, description = "Project not found"))
)]
async fn update_project(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateProjectRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = crate::routes::authenticate(&state, &method, &uri, &headers).await?;
        let name = body.name.as_deref().map(str::trim);
        if name.is_some_and(|name| name.is_empty() || name.chars().count() > 200) {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        let owner = sqlx::query_scalar::<_, Uuid>(
            "SELECT owner_user_id FROM projects WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        if owner != principal.user_id.as_uuid() {
            let req = resource_request(
                principal.user_id,
                "projects",
                "project",
                id,
                "edit",
                AccessLevel::Edit,
            );
            authorize(&mut tx, &req, ErrorCode::NotFound).await?;
        }
        let row = sqlx::query_as::<_, ProjectRow>(
            "UPDATE projects SET name = COALESCE($2, name), description = COALESCE($3, description),
                instructions = COALESCE($4, instructions), updated_at = now()
             WHERE id = $1 AND deleted_at IS NULL
             RETURNING id, owner_user_id, name, description, instructions, created_at, updated_at",
        )
        .bind(id)
        .bind(name)
        .bind(body.description)
        .bind(body.instructions)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(project_dto(row, principal.user_id.as_uuid())).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}
