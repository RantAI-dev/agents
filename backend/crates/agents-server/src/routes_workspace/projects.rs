//! Project CRUD, detail, Group Project scope, and child resource routing (Wave 1 SOTA).

use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::common::{
    ApiResult, CreateProjectRequest, PageQuery, ProjectDto, ProjectPage, UpdateProjectRequest,
    internal, next_cursor, page_limit,
};
use super::project_access::{
    evaluate_project_access, project_visibility_summary, projects_feature_enabled,
    require_project_access, user_org_unit_ids,
};
use super::project_dto::{PROJECT_CAPACITY_TOKENS, ProjectDetailDto, compute_capacity_percent};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

type RichProjectRow = (
    Uuid,
    Uuid,
    String,
    String,
    String,
    DateTime<Utc>,
    DateTime<Utc>,
    Option<Uuid>,
    bool,
);

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_projects, create_project))
        .routes(routes!(get_project, update_project, delete_project))
        .merge(super::project_grants::router())
        .merge(super::project_knowledge::router())
}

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
        (status = 200, description = "Authorized projects visible to the caller", body = ProjectPage),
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
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        if !projects_feature_enabled(&mut tx).await? {
            tx.commit().await.map_err(|_| internal())?;
            return Ok(Json(ProjectPage {
                data: Vec::new(),
                next_cursor: None,
            })
            .into_response());
        }
        let limit = page_limit(query.limit);
        let unit_ids = user_org_unit_ids(&mut tx, principal.user_id).await?;
        let rows = sqlx::query_as::<_, RichProjectRow>(
            "SELECT p.id, p.owner_user_id, p.name, p.description, p.instructions, \
                    p.created_at, p.updated_at, p.org_unit_id, p.use_account_memory \
             FROM projects p \
             WHERE p.deleted_at IS NULL \
               AND (p.owner_user_id = $3 OR EXISTS ( \
                 SELECT 1 FROM resource_grants g \
                 WHERE g.tenant_id = p.tenant_id \
                   AND g.resource_kind = 'project' \
                   AND g.resource_id = p.id \
                   AND ((g.principal_kind = 'user' AND g.principal_id = $3) \
                        OR (g.principal_kind = 'org_unit' AND g.principal_id = ANY($4)) \
                        OR (g.principal_kind = 'tenant' AND g.principal_id = g.tenant_id)))) \
               AND ($1::uuid IS NULL OR p.id < $1::uuid) \
             ORDER BY p.id DESC LIMIT $2",
        )
        .bind(query.cursor)
        .bind(limit)
        .bind(principal.user_id.as_uuid())
        .bind(&unit_ids)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;

        let cursor = next_cursor(&rows, |row| row.0, limit);
        let viewer = principal.user_id.as_uuid();
        let mut data = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(access) = evaluate_project_access(&mut tx, principal.user_id, row.0).await?
            else {
                continue;
            };
            let visibility = project_visibility_summary(&mut tx, row.0, row.1).await?;
            let (file_count, kb_count): (i64, i64) = sqlx::query_as(
                "SELECT \
                   (SELECT COUNT(*) FROM project_files WHERE tenant_id = $1 AND project_id = $2), \
                   (SELECT COUNT(*) FROM project_knowledge_bases pkb \
                      JOIN knowledge_base_refs kb ON kb.tenant_id = pkb.tenant_id AND kb.id = pkb.kb_id \
                      WHERE pkb.tenant_id = $1 AND pkb.project_id = $2)",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(row.0)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
            data.push(ProjectDto {
                id: row.0,
                name: row.2,
                description: row.3,
                instructions: row.4,
                created_at: format_iso_utc(row.5),
                updated_at: format_iso_utc(row.6),
                owned_by_me: row.1 == viewer,
                can_edit: access.can_edit,
                can_manage_access: access.can_manage_access,
                use_account_memory: row.8,
                visibility: Some(visibility),
                org_unit_id: row.7,
                file_count,
                kb_count,
            });
        }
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
    get,
    path = "/v1/projects/{id}",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Project UUID v7")),
    responses(
        (status = 200, description = "Project workspace details and capabilities", body = ProjectDetailDto),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Project not found")
    )
)]
async fn get_project(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let access =
            require_project_access(&mut tx, principal.user_id, id, AccessLevel::View).await?;
        let row: RichProjectRow = sqlx::query_as(
            "SELECT id, owner_user_id, name, description, instructions, \
                    created_at, updated_at, org_unit_id, use_account_memory \
             FROM projects WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        let org_unit_name: Option<String> = match row.7 {
            Some(uid) => {
                sqlx::query_scalar("SELECT name FROM org_units WHERE tenant_id = $1 AND id = $2")
                    .bind(principal.tenant_id.as_uuid())
                    .bind(uid)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?
            }
            None => None,
        };
        let visibility = project_visibility_summary(&mut tx, row.0, row.1).await?;
        let (file_count, total_tokens): (i64, i64) = sqlx::query_as(
            "SELECT COUNT(*), COALESCE(SUM(token_estimate), 0)::bigint \
             FROM project_files WHERE tenant_id = $1 AND project_id = $2",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        let kb_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_knowledge_bases pkb \
             JOIN knowledge_base_refs kb ON kb.tenant_id = pkb.tenant_id AND kb.id = pkb.kb_id \
             WHERE pkb.tenant_id = $1 AND pkb.project_id = $2",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        Ok(Json(ProjectDetailDto {
            id: row.0,
            name: row.2,
            description: row.3,
            instructions: row.4,
            created_at: format_iso_utc(row.5),
            updated_at: format_iso_utc(row.6),
            owned_by_me: row.1 == principal.user_id.as_uuid(),
            can_view: access.can_view,
            can_edit: access.can_edit,
            can_manage_access: access.can_manage_access,
            visibility,
            use_account_memory: row.8,
            org_unit_id: row.7,
            org_unit_name,
            file_count,
            kb_count,
            total_tokens,
            capacity_limit_tokens: PROJECT_CAPACITY_TOKENS,
            capacity_percent: compute_capacity_percent(total_tokens),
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
        (status = 201, description = "Created project with Admin creator grant (and optional Group grant)", body = ProjectDto),
        (status = 400, description = "Invalid project name"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Projects feature disabled")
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
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let name = body.name.trim();
        if name.is_empty() || name.chars().count() > 200 {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        if !projects_feature_enabled(&mut tx).await? {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        if let Some(unit_id) = body.org_unit_id {
            let exists: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM org_units WHERE tenant_id = $1 AND id = $2",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(unit_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            if exists.is_none() {
                return Err(ApiError::new(ErrorCode::NotFound));
            }
        }
        let id = Uuid::now_v7();
        let use_account_memory = body.use_account_memory.unwrap_or(false);
        sqlx::query(
            "INSERT INTO projects \
               (id, tenant_id, owner_user_id, name, description, instructions, org_unit_id, use_account_memory) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(name)
        .bind(body.description.unwrap_or_default())
        .bind(body.instructions.unwrap_or_default())
        .bind(body.org_unit_id)
        .bind(use_account_memory)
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

        // Group Project: grant the selected org_unit Edit access immediately.
        if let Some(unit_id) = body.org_unit_id {
            RbacStore::upsert_resource_grant(
                &mut tx,
                "project",
                id,
                PrincipalKind::OrgUnit,
                unit_id,
                AccessLevel::Edit,
            )
            .await
            .map_err(|_| internal())?;
        }

        let row = sqlx::query_as::<_, RichProjectRow>(
            "SELECT id, owner_user_id, name, description, instructions, \
                    created_at, updated_at, org_unit_id, use_account_memory \
             FROM projects WHERE id = $1",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        let visibility = project_visibility_summary(&mut tx, id, row.1).await?;
        tx.commit().await.map_err(|_| internal())?;

        Ok((
            StatusCode::CREATED,
            Json(ProjectDto {
                id: row.0,
                name: row.2,
                description: row.3,
                instructions: row.4,
                created_at: format_iso_utc(row.5),
                updated_at: format_iso_utc(row.6),
                owned_by_me: true,
                can_edit: true,
                can_manage_access: true,
                use_account_memory: row.8,
                visibility: Some(visibility),
                org_unit_id: row.7,
                file_count: 0,
                kb_count: 0,
            }),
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
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_project_access(&mut tx, principal.user_id, id, AccessLevel::Admin).await?;
        let affected = sqlx::query(
            "UPDATE projects SET deleted_at = now(), updated_at = now() \
             WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?
        .rows_affected();
        if affected == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        // Detach chats pointing at the soft-deleted project so they remain accessible as regular chats.
        sqlx::query(
            "UPDATE chat_sessions SET project_id = NULL, updated_at = now() \
             WHERE tenant_id = $1 AND project_id = $2",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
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
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let name = body.name.as_deref().map(str::trim);
        if name.is_some_and(|n| n.is_empty() || n.chars().count() > 200) {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        let access =
            require_project_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        if let Some(unit_id) = body.org_unit_id {
            let exists: Option<Uuid> =
                sqlx::query_scalar("SELECT id FROM org_units WHERE tenant_id = $1 AND id = $2")
                    .bind(principal.tenant_id.as_uuid())
                    .bind(unit_id)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?;
            if exists.is_none() {
                return Err(ApiError::new(ErrorCode::NotFound));
            }
        }
        let row = sqlx::query_as::<_, RichProjectRow>(
            "UPDATE projects \
             SET name = COALESCE($2, name), \
                 description = COALESCE($3, description), \
                 instructions = COALESCE($4, instructions), \
                 use_account_memory = COALESCE($5, use_account_memory), \
                 org_unit_id = COALESCE($6, org_unit_id), \
                 updated_at = now() \
             WHERE id = $1 AND deleted_at IS NULL \
             RETURNING id, owner_user_id, name, description, instructions, \
                       created_at, updated_at, org_unit_id, use_account_memory",
        )
        .bind(id)
        .bind(name)
        .bind(body.description)
        .bind(body.instructions)
        .bind(body.use_account_memory)
        .bind(body.org_unit_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let visibility = project_visibility_summary(&mut tx, row.0, row.1).await?;
        let (file_count, kb_count): (i64, i64) = sqlx::query_as(
            "SELECT \
               (SELECT COUNT(*) FROM project_files WHERE tenant_id = $1 AND project_id = $2), \
               (SELECT COUNT(*) FROM project_knowledge_bases pkb \
                  JOIN knowledge_base_refs kb ON kb.tenant_id = pkb.tenant_id AND kb.id = pkb.kb_id \
                  WHERE pkb.tenant_id = $1 AND pkb.project_id = $2)",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(row.0)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(ProjectDto {
            id: row.0,
            name: row.2,
            description: row.3,
            instructions: row.4,
            created_at: format_iso_utc(row.5),
            updated_at: format_iso_utc(row.6),
            owned_by_me: row.1 == principal.user_id.as_uuid(),
            can_edit: access.can_edit,
            can_manage_access: access.can_manage_access,
            use_account_memory: row.8,
            visibility: Some(visibility),
            org_unit_id: row.7,
            file_count,
            kb_count,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}
