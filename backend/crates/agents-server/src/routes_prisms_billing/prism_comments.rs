//! Collaborative & AI-fix comments on Prisms (workspace RBAC + invited external reviewers).
//!
//! - `AccessLevel::View` (including shared users, org-unit groups, and workspace-wide grants) can
//!   list, post, and reply to comments.
//! - `AccessLevel::Edit` / `Admin` / Owner can resolve/reopen comments, delete any comment, and
//!   re-pin placements.
//! - Invited external reviewers holding a valid `/s/invite/{token}` can read and post comments
//!   pinned to the invited version, with sanitized author fields.

use agents_core::authz::AuthzDecision;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_kernel::{ApiError, ErrorCode, UserId};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    CreatePrismCommentRequest, PrismCommentDto, PrismCommentPlacementDto, PrismCommentsQuery,
    PrismCommentsResponse, PutPrismCommentPlacementRequest, UpdatePrismCommentRequest,
};
use super::idempotency;
use super::prism_comment_motion::{load_version_film, validate_motion_anchor};
use super::prism_comment_store::fetch_roots;
use super::prism_comment_support::{
    assemble_page, clean_body, comment_scope, insert_exact_placement, invalid, load_comment_dto,
    member_author, page_limit, parse_anchor_kind, placement_dto, require_live_prism,
};
pub(crate) use super::prism_invite_comments::{create_invite_comment, list_invite_comments};
use super::shared::{authenticate, authorize, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::{ApiResult, internal};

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

#[utoipa::path(
    get, path = "/v1/prisms/{id}/comments", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("version" = Option<i32>, Query), ("cursor" = Option<Uuid>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = PrismCommentsResponse), (status = 401), (status = 404))
)]
async fn list_prism_comments(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<PrismCommentsQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if query.version.is_some_and(|version| version <= 0) {
            return Err(invalid());
        }
        let limit = page_limit(query.limit)?;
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
        let tenant = principal.tenant_id.as_uuid();
        require_live_prism(tx.conn(), tenant, id).await?;
        let mut roots = fetch_roots(
            tx.conn(),
            tenant,
            id,
            query.version,
            query.cursor,
            limit + 1,
        )
        .await?;
        let has_more = i64::try_from(roots.len()).unwrap_or(0) > limit;
        if has_more {
            roots.truncate(usize::try_from(limit).unwrap_or(0));
        }
        let next_cursor = if has_more {
            roots.last().map(|record| record.id)
        } else {
            None
        };
        let data = assemble_page(tx.conn(), tenant, id, roots, None, None).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(PrismCommentsResponse {
            can_resolve,
            data,
            next_cursor,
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
    payload: Result<Json<CreatePrismCommentRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let req = match super::motion_body::parse_json(payload) {
        Ok(value) => value,
        Err(err) => return err.into_response(&request_id::current()),
    };
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let body = clean_body(&req.body)?;
        let raw_anchor = req.anchor.clone().unwrap_or_else(|| json!({}));
        if !raw_anchor.is_object() {
            return Err(invalid());
        }
        let explicit_kind = req
            .anchor_kind
            .as_deref()
            .map(str::trim)
            .filter(|kind| !kind.is_empty());
        let parsed_kind = parse_anchor_kind(req.anchor_kind.as_deref())?;
        let idem_key = idempotency::optional_key(&headers)?;

        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "view", AccessLevel::View),
            ErrorCode::NotFound,
        )
        .await?;
        let tenant = principal.tenant_id.as_uuid();
        let prism_row: Option<(String, Option<i32>)> = sqlx::query_as(
            "SELECT kind, prism_current_version(tenant_id, id) \
             FROM prisms WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR SHARE",
        )
        .bind(tenant)
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((prism_kind, published)) = prism_row else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let is_motion_prism = prism_kind == "motion";
        if !is_motion_prism && parsed_kind == "motion" {
            return Err(invalid());
        }

        if let Some(parent_id) = req.parent_id {
            let parent: Option<(Option<Uuid>,)> = sqlx::query_as(
                "SELECT parent_id FROM prism_comments \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
            )
            .bind(tenant)
            .bind(id)
            .bind(parent_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            let Some((parent_parent,)) = parent else {
                return Err(ApiError::new(ErrorCode::NotFound));
            };
            if parent_parent.is_some() {
                return Err(invalid());
            }
            let root: Option<(i32, String, Value, i32)> = sqlx::query_as(
                "SELECT version, anchor_kind, anchor_json, revision \
                 FROM prism_comments \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND parent_id IS NULL \
                 FOR UPDATE",
            )
            .bind(tenant)
            .bind(id)
            .bind(parent_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            let Some((root_version, root_kind, root_anchor, root_revision)) = root else {
                return Err(ApiError::new(ErrorCode::NotFound));
            };
            if req.version.is_some_and(|version| version != root_version) {
                return Err(invalid());
            }
            if is_motion_prism && root_kind != "motion" {
                return Err(invalid());
            }
            if let Some(kind) = explicit_kind
                && parse_anchor_kind(Some(kind))? != root_kind
            {
                return Err(invalid());
            }
            if let Some(anchor) = req.anchor.as_ref()
                && (!anchor.is_object() || *anchor != root_anchor)
            {
                return Err(invalid());
            }
            let scope = if root_kind == "motion" {
                let key =
                    idem_key.ok_or_else(|| ApiError::new(ErrorCode::IdempotencyKeyRequired))?;
                let payload = json!({
                    "version": root_version,
                    "parentId": parent_id,
                    "anchorKind": root_kind,
                    "anchor": root_anchor,
                    "body": body,
                });
                Some(comment_scope(
                    format!("user:{}", principal.user_id.as_uuid()),
                    id,
                    key,
                    &payload,
                )?)
            } else {
                None
            };
            if let Some(scope) = &scope
                && let Some(replay) = idempotency::begin(tx.conn(), tenant, scope).await?
            {
                return Ok(idempotency::replay_response(replay));
            }
            if is_motion_prism {
                super::motion_gate::require_motion_capability(
                    agents_worker::motion::MotionCapability::Review,
                    principal.tenant_id,
                )?;
            }
            let (author_label, author_email) =
                member_author(tx.conn(), principal.user_id.as_uuid()).await?;
            let new_revision = root_revision.checked_add(1).ok_or_else(internal)?;
            let updated = sqlx::query(
                "UPDATE prism_comments SET revision = $4, updated_at = now() \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
            )
            .bind(tenant)
            .bind(id)
            .bind(parent_id)
            .bind(new_revision)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            if updated.rows_affected() != 1 {
                return Err(internal());
            }
            let reply_id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO prism_comments \
                   (id, tenant_id, prism_id, version, parent_id, author_user_id, author_label, \
                    author_email, anchor_kind, anchor_json, body, status, revision) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'open', 1)",
            )
            .bind(reply_id)
            .bind(tenant)
            .bind(id)
            .bind(root_version)
            .bind(parent_id)
            .bind(principal.user_id.as_uuid())
            .bind(&author_label)
            .bind(author_email.as_deref())
            .bind(&root_kind)
            .bind(&root_anchor)
            .bind(&body)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            let dto = load_comment_dto(tx.conn(), tenant, id, reply_id)
                .await?
                .ok_or_else(internal)?;
            let body_value = serde_json::to_value(&dto).map_err(|_| internal())?;
            if let Some(scope) = &scope {
                idempotency::store(tx.conn(), tenant, scope, 201, &body_value).await?;
            }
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
                    metadata: json!({
                        "commentId": reply_id,
                        "version": root_version,
                        "anchorKind": root_kind,
                        "isReply": true,
                        "revision": new_revision,
                    }),
                },
            )
            .await
            .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            return Ok((StatusCode::CREATED, Json(body_value)).into_response());
        }

        if is_motion_prism && parsed_kind != "motion" {
            return Err(invalid());
        }
        let motion = is_motion_prism;
        let (version, anchor_kind, anchor, scope) = if motion {
            let version = req.version.ok_or_else(invalid)?;
            if version <= 0 {
                return Err(invalid());
            }
            let key = idem_key.ok_or_else(|| ApiError::new(ErrorCode::IdempotencyKeyRequired))?;
            let film = load_version_film(&state, tx.conn(), tenant, id, version).await?;
            let canonical = validate_motion_anchor(&film, &raw_anchor)?;
            let payload = json!({
                "version": version,
                "parentId": Value::Null,
                "anchorKind": "motion",
                "anchor": canonical,
                "body": body,
            });
            let scope = comment_scope(
                format!("user:{}", principal.user_id.as_uuid()),
                id,
                key,
                &payload,
            )?;
            (version, "motion", canonical, Some(scope))
        } else {
            let version = match req.version {
                Some(version) => version,
                None => published.ok_or_else(|| {
                    ApiError::new(ErrorCode::Conflict)
                        .message("This Prism has no published version to comment on yet.")
                })?,
            };
            if version <= 0 {
                return Err(invalid());
            }
            (version, parsed_kind, raw_anchor, None)
        };
        if let Some(scope) = &scope
            && let Some(replay) = idempotency::begin(tx.conn(), tenant, scope).await?
        {
            return Ok(idempotency::replay_response(replay));
        }
        if motion {
            super::motion_gate::require_motion_capability(
                agents_worker::motion::MotionCapability::Review,
                principal.tenant_id,
            )?;
        }
        let (author_label, author_email) =
            member_author(tx.conn(), principal.user_id.as_uuid()).await?;
        let comment_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO prism_comments \
               (id, tenant_id, prism_id, version, parent_id, author_user_id, author_label, \
                author_email, anchor_kind, anchor_json, body, status, revision) \
             VALUES ($1, $2, $3, $4, NULL, $5, $6, $7, $8, $9, $10, 'open', 1)",
        )
        .bind(comment_id)
        .bind(tenant)
        .bind(id)
        .bind(version)
        .bind(principal.user_id.as_uuid())
        .bind(&author_label)
        .bind(author_email.as_deref())
        .bind(anchor_kind)
        .bind(&anchor)
        .bind(&body)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        if motion {
            insert_exact_placement(
                tx.conn(),
                tenant,
                id,
                comment_id,
                version,
                &anchor,
                "original",
            )
            .await?;
        }
        let dto = load_comment_dto(tx.conn(), tenant, id, comment_id)
            .await?
            .ok_or_else(internal)?;
        let body_value = serde_json::to_value(&dto).map_err(|_| internal())?;
        if let Some(scope) = &scope {
            idempotency::store(tx.conn(), tenant, scope, 201, &body_value).await?;
        }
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
                metadata: json!({
                    "commentId": comment_id,
                    "version": version,
                    "anchorKind": anchor_kind,
                    "isReply": false,
                    "revision": dto.revision,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::CREATED, Json(body_value)).into_response())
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
    payload: Result<Json<UpdatePrismCommentRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let req = match super::motion_body::parse_json(payload) {
        Ok(value) => value,
        Err(err) => return err.into_response(&request_id::current()),
    };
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
            Some(_) => return Err(invalid()),
        };
        if next_body.is_none() && next_status.is_none() {
            return Err(invalid());
        }

        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "view", AccessLevel::View),
            ErrorCode::NotFound,
        )
        .await?;
        super::motion_gate::require_motion_review_if_motion(tx.conn(), principal.tenant_id, id)
            .await?;
        let tenant = principal.tenant_id.as_uuid();
        require_live_prism(tx.conn(), tenant, id).await?;
        let target: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT parent_id FROM prism_comments \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
        )
        .bind(tenant)
        .bind(id)
        .bind(comment_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(target_parent) = target else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let root_id = target_parent.unwrap_or(comment_id);
        let locked: Option<i32> = sqlx::query_scalar(
            "SELECT revision FROM prism_comments \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND parent_id IS NULL \
             FOR UPDATE",
        )
        .bind(tenant)
        .bind(id)
        .bind(root_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(locked_revision) = locked else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let existing: Option<(Option<Uuid>, String, String, Option<i32>)> = sqlx::query_as(
            "SELECT author_user_id, body, status, resolved_in_version \
             FROM prism_comments WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
        )
        .bind(tenant)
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

        sqlx::query(
            "UPDATE prism_comments \
             SET body = $4, status = $5, resolved_in_version = $6, resolved_by_user_id = $7, \
                 updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
        )
        .bind(tenant)
        .bind(id)
        .bind(comment_id)
        .bind(&final_body)
        .bind(final_status)
        .bind(resolved_in_version)
        .bind(resolved_by)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        let new_revision = locked_revision.checked_add(1).ok_or_else(internal)?;
        let updated = sqlx::query(
            "UPDATE prism_comments SET revision = $4, updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
        )
        .bind(tenant)
        .bind(id)
        .bind(root_id)
        .bind(new_revision)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        if updated.rows_affected() != 1 {
            return Err(internal());
        }
        let dto = load_comment_dto(tx.conn(), tenant, id, comment_id)
            .await?
            .ok_or_else(internal)?;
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
                metadata: json!({
                    "commentId": comment_id,
                    "status": final_status,
                    "resolvedInVersion": resolved_in_version,
                    "revision": new_revision,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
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
        super::motion_gate::require_motion_review_if_motion(tx.conn(), principal.tenant_id, id)
            .await?;
        let tenant = principal.tenant_id.as_uuid();
        require_live_prism(tx.conn(), tenant, id).await?;
        let target: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT parent_id FROM prism_comments \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
        )
        .bind(tenant)
        .bind(id)
        .bind(comment_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(target_parent) = target else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let root_id = target_parent.unwrap_or(comment_id);
        let locked: Option<i32> = sqlx::query_scalar(
            "SELECT revision FROM prism_comments \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND parent_id IS NULL \
             FOR UPDATE",
        )
        .bind(tenant)
        .bind(id)
        .bind(root_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(locked_revision) = locked else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let author: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT author_user_id FROM prism_comments \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
        )
        .bind(tenant)
        .bind(id)
        .bind(comment_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(author_uid) = author else {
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
        let next_revision = locked_revision.checked_add(1).ok_or_else(internal)?;
        if comment_id == root_id {
            let updated = sqlx::query(
                "UPDATE prism_comments SET revision = $4, updated_at = now() \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
            )
            .bind(tenant)
            .bind(id)
            .bind(root_id)
            .bind(next_revision)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            if updated.rows_affected() != 1 {
                return Err(internal());
            }
            sqlx::query(
                "DELETE FROM prism_comments WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
            )
            .bind(tenant)
            .bind(id)
            .bind(root_id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        } else {
            sqlx::query(
                "DELETE FROM prism_comments WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
            )
            .bind(tenant)
            .bind(id)
            .bind(comment_id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            let updated = sqlx::query(
                "UPDATE prism_comments SET revision = $4, updated_at = now() \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
            )
            .bind(tenant)
            .bind(id)
            .bind(root_id)
            .bind(next_revision)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            if updated.rows_affected() != 1 {
                return Err(internal());
            }
        }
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
                metadata: json!({
                    "commentId": comment_id,
                    "revision": next_revision,
                }),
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

#[utoipa::path(
    put, path = "/v1/prisms/{id}/comments/{rootId}/placements/{version}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("rootId" = Uuid, Path), ("version" = i32, Path)),
    request_body = PutPrismCommentPlacementRequest,
    responses(
        (status = 200, body = PrismCommentPlacementDto),
        (status = 400), (status = 401), (status = 403), (status = 404), (status = 409)
    )
)]
async fn put_prism_comment_placement(
    State(state): State<AppState>,
    Path((id, root_id, version)): Path<(Uuid, Uuid, i32)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<PutPrismCommentPlacementRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let req = match super::motion_body::parse_json(payload) {
        Ok(value) => value,
        Err(err) => return err.into_response(&request_id::current()),
    };
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let raw_anchor = req.anchor.ok_or_else(invalid)?;
        if !raw_anchor.is_object() {
            return Err(invalid());
        }
        let expected = req.expected_placement_revision.ok_or_else(invalid)?;
        if expected < 0 || version <= 0 {
            return Err(invalid());
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "view", AccessLevel::View),
            ErrorCode::NotFound,
        )
        .await?;
        super::motion_gate::require_motion_review_if_motion(
            tx.conn(),
            principal.tenant_id,
            id,
        )
        .await?;
        let can_edit = RbacStore::authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "edit", AccessLevel::Edit),
        )
        .await
        .map(|d| matches!(d, AuthzDecision::Allow))
        .unwrap_or(false);
        if !can_edit {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        let tenant = principal.tenant_id.as_uuid();
        require_live_prism(tx.conn(), tenant, id).await?;
        let root: Option<(i32, String, Value)> = sqlx::query_as(
            "SELECT version, anchor_kind, anchor_json \
             FROM prism_comments \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND parent_id IS NULL \
             FOR UPDATE",
        )
        .bind(tenant)
        .bind(id)
        .bind(root_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((root_version, root_kind, root_anchor)) = root else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if root_kind != "motion" {
            return Err(invalid());
        }
        let existing: Option<(i32, String, Value)> = sqlx::query_as(
            "SELECT placement_revision, mapping_state, provenance_json \
             FROM prism_comment_placements \
             WHERE tenant_id = $1 AND prism_id = $2 AND root_id = $3 AND version = $4 \
             FOR UPDATE",
        )
        .bind(tenant)
        .bind(id)
        .bind(root_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let current_revision = existing.as_ref().map_or(0, |(revision, _, _)| *revision);
        if expected != current_revision {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("The placement changed. Refresh and try again."));
        }
        let film = load_version_film(&state, tx.conn(), tenant, id, version).await?;
        let anchor = validate_motion_anchor(&film, &raw_anchor)?;
        let (mapping_state, provenance) = if version == root_version {
            let existing_state = existing.as_ref().map(|(_, state, _)| state.as_str());
            if anchor != root_anchor || existing_state.is_some_and(|state| state != "exact") {
                return Err(invalid());
            }
            let provenance = existing
                .as_ref()
                .map_or_else(|| json!({"source": "original", "actorUserId": Value::Null}), |(_, _, value)| value.clone());
            ("exact", provenance)
        } else {
            (
                "manually_pinned",
                json!({
                    "source": "manual_pin",
                    "actorUserId": principal.user_id.as_uuid(),
                    "previousRevision": current_revision,
                }),
            )
        };
        let (returned_anchor, returned_state, placement_revision, returned_provenance, updated_at): (
            Value,
            String,
            i32,
            Value,
            chrono::DateTime<chrono::Utc>,
        ) = if existing.is_some() {
            sqlx::query_as(
                "UPDATE prism_comment_placements \
                 SET anchor_json = $5, mapping_state = $6, provenance_json = $7, \
                     placement_revision = placement_revision + 1, updated_at = now() \
                 WHERE tenant_id = $1 AND prism_id = $2 AND root_id = $3 AND version = $4 \
                 RETURNING anchor_json, mapping_state, placement_revision, provenance_json, updated_at",
            )
            .bind(tenant)
            .bind(id)
            .bind(root_id)
            .bind(version)
            .bind(&anchor)
            .bind(mapping_state)
            .bind(&provenance)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?
        } else {
            sqlx::query_as(
                "INSERT INTO prism_comment_placements \
                   (tenant_id, prism_id, root_id, version, anchor_json, mapping_state, \
                    placement_revision, provenance_json) \
                 VALUES ($1, $2, $3, $4, $5, $6, 1, $7) \
                 RETURNING anchor_json, mapping_state, placement_revision, provenance_json, updated_at",
            )
            .bind(tenant)
            .bind(id)
            .bind(root_id)
            .bind(version)
            .bind(&anchor)
            .bind(mapping_state)
            .bind(&provenance)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?
        };
        let dto = placement_dto(
            version,
            returned_anchor,
            returned_state,
            placement_revision,
            returned_provenance,
            updated_at,
        );
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                ip_addr: None,
                request_id: request_id::current(),
                action: "prism.comment.placement.updated".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                metadata: json!({
                    "commentId": root_id,
                    "version": version,
                    "placementRevision": placement_revision,
                    "mappingState": mapping_state,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_prism_comments, create_prism_comment))
        .routes(routes!(update_prism_comment, delete_prism_comment))
        .routes(routes!(put_prism_comment_placement))
        .layer(axum::extract::DefaultBodyLimit::max(
            super::motion_body::MOTION_JSON_BODY_LIMIT,
        ))
}
