//! Collaborative & AI-fix comments on Prisms (workspace RBAC + invited external reviewers).
//!
//! - `AccessLevel::View` (including shared users, org-unit groups, and workspace-wide grants) can
//!   list, post, and reply to comments.
//! - `AccessLevel::Edit` / `Admin` / Owner can resolve/reopen comments, delete any comment, and
//!   trigger AI fixes from comments.
//! - Invited external reviewers holding a valid `/s/invite/{token}` can read and post comments
//!   tagged with their invited email via narrow `SECURITY DEFINER` DB helpers.

use agents_core::authz::AuthzDecision;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_kernel::{ApiError, ErrorCode, UserId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::Value;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    CreatePrismCommentRequest, PrismCommentDto, PrismCommentsResponse, UpdatePrismCommentRequest,
};
use super::shared::{authenticate, authorize, hex_to_bytes, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::{ApiResult, internal};

const MAX_COMMENT_BODY: usize = 4000;

type CommentRow = (
    Uuid,
    Uuid,
    i32,
    Option<Uuid>,
    Option<Uuid>,
    String,
    Option<String>,
    String,
    Value,
    String,
    String,
    Option<i32>,
    DateTime<Utc>,
);

fn row_to_dto(r: CommentRow) -> PrismCommentDto {
    PrismCommentDto {
        id: r.0,
        prism_id: r.1,
        version: r.2,
        parent_id: r.3,
        author_user_id: r.4,
        author_label: r.5,
        author_email: r.6,
        anchor_kind: r.7,
        anchor: r.8,
        body: r.9,
        status: r.10,
        resolved_in_version: r.11,
        created_at: format_iso_utc(r.12),
    }
}

fn authz_req(user: UserId, id: Uuid, permission: &str, level: AccessLevel) -> AuthzRequest {
    AuthzRequest {
        user_id: user,
        feature_key: "prisms".to_owned(),
        permission: format!("prism.{permission}"),
        resource_kind: "prism".to_owned(),
        resource_id: id,
        required_level: level,
        target_org_unit_id: None,
    }
}

fn parse_anchor_kind(raw: Option<&str>) -> Result<&'static str, ApiError> {
    match raw.map(str::trim) {
        None | Some("") | Some("general") => Ok("general"),
        Some("element") => Ok("element"),
        Some("text") => Ok("text"),
        Some("code_line") => Ok("code_line"),
        Some(_) => Err(ApiError::new(ErrorCode::InvalidRequest)),
    }
}

fn clean_body(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_COMMENT_BODY {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    Ok(trimmed.to_owned())
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/comments", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = PrismCommentsResponse), (status = 401), (status = 404))
)]
async fn list_prism_comments(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "view", AccessLevel::View),
            ErrorCode::NotFound,
        )
        .await?;
        let can_resolve = RbacStore::authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "edit", AccessLevel::Edit),
        )
        .await
        .map(|d| matches!(d, AuthzDecision::Allow))
        .unwrap_or(false);

        let rows: Vec<CommentRow> = sqlx::query_as(
            "SELECT id, prism_id, version, parent_id, author_user_id, author_label, author_email, \
                    anchor_kind, anchor_json, body, status, resolved_in_version, created_at \
             FROM prism_comments \
             WHERE tenant_id = $1 AND prism_id = $2 \
             ORDER BY created_at ASC LIMIT 300",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        Ok(Json(PrismCommentsResponse {
            can_resolve,
            data: rows.into_iter().map(row_to_dto).collect(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/prisms/{id}/comments", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = CreatePrismCommentRequest,
    responses((status = 201, body = PrismCommentDto), (status = 400), (status = 401), (status = 404))
)]
async fn create_prism_comment(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(req): Json<CreatePrismCommentRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let body = clean_body(&req.body)?;
        let anchor_kind = parse_anchor_kind(req.anchor_kind.as_deref())?;
        let anchor = req.anchor.unwrap_or_else(|| serde_json::json!({}));
        if !anchor.is_object() {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }

        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "view", AccessLevel::View),
            ErrorCode::NotFound,
        )
        .await?;

        let published: Option<i32> = sqlx::query_scalar(
            "SELECT prism_current_version(tenant_id, id) FROM prisms \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        let version = match req.version {
            Some(version) => version,
            None => published.ok_or_else(|| {
                ApiError::new(ErrorCode::Conflict)
                    .message("This Prism has no published version to comment on yet.")
            })?,
        };
        if version <= 0 {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }

        if let Some(parent_id) = req.parent_id {
            let exists: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM prism_comments WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(id)
            .bind(parent_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            if exists.is_none() {
                return Err(ApiError::new(ErrorCode::NotFound));
            }
        }

        let (display_name, email): (String, String) = sqlx::query_as(
            "SELECT display_name, email FROM users WHERE id = $1",
        )
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .unwrap_or_else(|| ("Workspace member".to_owned(), String::new()));

        let author_label = if display_name.trim().is_empty() {
            email.clone()
        } else {
            display_name
        };
        let author_email = (!email.trim().is_empty()).then_some(email);
        let comment_id = Uuid::now_v7();

        let row: CommentRow = sqlx::query_as(
            "INSERT INTO prism_comments \
               (id, tenant_id, prism_id, version, parent_id, author_user_id, author_label, \
                author_email, anchor_kind, anchor_json, body, status) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'open') \
             RETURNING id, prism_id, version, parent_id, author_user_id, author_label, author_email, \
                       anchor_kind, anchor_json, body, status, resolved_in_version, created_at",
        )
        .bind(comment_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(version)
        .bind(req.parent_id)
        .bind(principal.user_id.as_uuid())
        .bind(&author_label)
        .bind(author_email.as_deref())
        .bind(anchor_kind)
        .bind(&anchor)
        .bind(&body)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;

        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                ip_addr: None,
                request_id: request_id::current(),
                action: "prism.comment.created".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                metadata: serde_json::json!({
                    "commentId": comment_id,
                    "version": version,
                    "anchorKind": anchor_kind,
                    "isReply": req.parent_id.is_some(),
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        Ok((StatusCode::CREATED, Json(row_to_dto(row))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    patch, path = "/v1/prisms/{id}/comments/{comment_id}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("comment_id" = Uuid, Path)),
    request_body = UpdatePrismCommentRequest,
    responses((status = 200, body = PrismCommentDto), (status = 400), (status = 401), (status = 403), (status = 404))
)]
async fn update_prism_comment(
    State(state): State<AppState>,
    Path((id, comment_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(req): Json<UpdatePrismCommentRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let next_body = match req.body.as_deref() {
            Some(raw) => Some(clean_body(raw)?),
            None => None,
        };
        let next_status = match req.status.as_deref() {
            None => None,
            Some("open") => Some("open"),
            Some("resolved") => Some("resolved"),
            Some(_) => return Err(ApiError::new(ErrorCode::InvalidRequest)),
        };
        if next_body.is_none() && next_status.is_none() {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }

        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "view", AccessLevel::View),
            ErrorCode::NotFound,
        )
        .await?;

        let existing: Option<(Option<Uuid>, String, String, Option<i32>)> = sqlx::query_as(
            "SELECT author_user_id, body, status, resolved_in_version \
             FROM prism_comments WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(comment_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((author_uid, cur_body, cur_status, cur_resolved_ver)) = existing else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };

        let is_author = author_uid == Some(principal.user_id.as_uuid());
        let can_edit_prism = RbacStore::authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "edit", AccessLevel::Edit),
        )
        .await
        .map(|d| matches!(d, AuthzDecision::Allow))
        .unwrap_or(false);

        if next_status.is_some() && !can_edit_prism {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        if next_body.is_some() && !is_author && !can_edit_prism {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }

        let final_body = next_body.unwrap_or(cur_body);
        let final_status = next_status.unwrap_or(cur_status.as_str());
        let resolved_in_version = match final_status {
            "resolved" => req.resolved_in_version.or(cur_resolved_ver),
            _ => None,
        };
        let resolved_by = (final_status == "resolved").then_some(principal.user_id.as_uuid());

        let row: CommentRow = sqlx::query_as(
            "UPDATE prism_comments \
             SET body = $4, status = $5, resolved_in_version = $6, resolved_by_user_id = $7, \
                 updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
             RETURNING id, prism_id, version, parent_id, author_user_id, author_label, author_email, \
                       anchor_kind, anchor_json, body, status, resolved_in_version, created_at",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(comment_id)
        .bind(&final_body)
        .bind(final_status)
        .bind(resolved_in_version)
        .bind(resolved_by)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;

        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                ip_addr: None,
                request_id: request_id::current(),
                action: "prism.comment.updated".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                metadata: serde_json::json!({
                    "commentId": comment_id,
                    "status": final_status,
                    "resolvedInVersion": resolved_in_version,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        Ok(Json(row_to_dto(row)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/prisms/{id}/comments/{comment_id}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("comment_id" = Uuid, Path)),
    responses((status = 204), (status = 401), (status = 403), (status = 404))
)]
async fn delete_prism_comment(
    State(state): State<AppState>,
    Path((id, comment_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "view", AccessLevel::View),
            ErrorCode::NotFound,
        )
        .await?;

        let author_uid: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT author_user_id FROM prism_comments \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(comment_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(author_uid) = author_uid else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };

        let is_author = author_uid == Some(principal.user_id.as_uuid());
        let can_edit_prism = RbacStore::authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "edit", AccessLevel::Edit),
        )
        .await
        .map(|d| matches!(d, AuthzDecision::Allow))
        .unwrap_or(false);
        if !is_author && !can_edit_prism {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }

        sqlx::query(
            "DELETE FROM prism_comments WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(comment_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;

        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                ip_addr: None,
                request_id: request_id::current(),
                action: "prism.comment.deleted".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                metadata: serde_json::json!({ "commentId": comment_id }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

fn valid_invite_token_shape(token: &str) -> bool {
    (1..=128).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Public token-authenticated comment list for `/s/invite/{token}/comments`.
pub(crate) async fn list_invite_comments(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Response {
    let req_id = request_id::current();
    if !valid_invite_token_shape(&token) {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };
    let digest = hex_to_bytes(&agents_mcp::sha256_hex(&token));
    let active: Option<Uuid> =
        match sqlx::query_scalar("SELECT prism_id FROM resolve_prism_email_invite($1)")
            .bind(digest.as_slice())
            .fetch_optional(pool.raw_pool())
            .await
        {
            Ok(v) => v,
            Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
        };
    if active.is_none() {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }

    let rows: Vec<CommentRow> = match sqlx::query_as(
        "SELECT id, prism_id, version, parent_id, author_user_id, author_label, author_email, \
                anchor_kind, anchor_json, body, status, resolved_in_version, created_at \
         FROM list_prism_invite_comments($1)",
    )
    .bind(digest.as_slice())
    .fetch_all(pool.raw_pool())
    .await
    {
        Ok(r) => r,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };

    Json(PrismCommentsResponse {
        can_resolve: false,
        data: rows.into_iter().map(row_to_dto).collect(),
    })
    .into_response()
}

/// Public token-authenticated comment create for `/s/invite/{token}/comments`.
pub(crate) async fn create_invite_comment(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Json(req): Json<CreatePrismCommentRequest>,
) -> Response {
    let req_id = request_id::current();
    if !valid_invite_token_shape(&token) {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    let body = match clean_body(&req.body) {
        Ok(b) => b,
        Err(e) => return e.into_response(&req_id),
    };
    let anchor_kind = match parse_anchor_kind(req.anchor_kind.as_deref()) {
        Ok(k) => k,
        Err(e) => return e.into_response(&req_id),
    };
    let anchor = req.anchor.unwrap_or_else(|| serde_json::json!({}));
    if !anchor.is_object() {
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    }
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };
    let digest = hex_to_bytes(&agents_mcp::sha256_hex(&token));
    let comment_id = Uuid::now_v7();

    let row: Option<CommentRow> = match sqlx::query_as(
        "SELECT id, prism_id, version, parent_id, author_user_id, author_label, author_email, \
                anchor_kind, anchor_json, body, status, resolved_in_version, created_at \
         FROM create_prism_invite_comment($1, $2, $3, $4, $5, $6)",
    )
    .bind(digest.as_slice())
    .bind(comment_id)
    .bind(&body)
    .bind(anchor_kind)
    .bind(&anchor)
    .bind(req.parent_id)
    .fetch_optional(pool.raw_pool())
    .await
    {
        Ok(r) => r,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some(row) = row else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };

    (StatusCode::CREATED, Json(row_to_dto(row))).into_response()
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_prism_comments, create_prism_comment))
        .routes(routes!(update_prism_comment, delete_prism_comment))
}
