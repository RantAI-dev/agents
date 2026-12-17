//! Public token-authenticated comment list/create for `/s/invite/{token}/comments`.

use agents_kernel::{ApiError, ErrorCode, TenantId};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::dto::{CreatePrismCommentRequest, PrismCommentsQuery, PrismCommentsResponse};
use super::idempotency;
use super::prism_comment_motion::{load_version_film, validate_motion_anchor};
use super::prism_comment_store::{
    comment_dto, fetch_comment, fetch_placements, fetch_roots, project_invite_records,
    sanitize_invite_placement,
};
use super::prism_comment_support::{
    assemble_page, clean_body, comment_scope, insert_exact_placement, invalid, page_limit,
    parse_anchor_kind,
};
use super::shared::hex_to_bytes;
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::{ApiResult, internal};

pub(crate) fn valid_invite_token_shape(token: &str) -> bool {
    (1..=128).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(crate) async fn resolve_invite_tenant(
    state: &AppState,
    token: &str,
) -> Result<Option<(Uuid, String)>, ApiError> {
    let Some(pool) = &state.db else {
        return Ok(None);
    };
    let digest_hex = agents_mcp::sha256_hex(token);
    let digest = hex_to_bytes(&digest_hex);
    let tenant: Option<Uuid> = sqlx::query_scalar("SELECT resolve_prism_invite_tenant($1)")
        .bind(digest.as_slice())
        .fetch_one(pool.raw_pool())
        .await
        .map_err(|_| internal())?;
    Ok(tenant.map(|tenant| (tenant, digest_hex)))
}

pub(crate) async fn invite_scope(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    token_digest_hex: &str,
) -> Result<Option<(Uuid, i32, String)>, ApiError> {
    let digest = hex_to_bytes(token_digest_hex);
    sqlx::query_as(
        "SELECT i.prism_id, i.version, i.email \
         FROM prism_email_invites i \
         JOIN prisms p \
           ON p.tenant_id = i.tenant_id AND p.id = i.prism_id AND p.deleted_at IS NULL \
         WHERE i.tenant_id = $1 AND i.token_hash = $2 \
           AND i.status = 'pending' AND i.expires_at > now() \
         FOR SHARE OF i",
    )
    .bind(tenant_id)
    .bind(digest.as_slice())
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| internal())
}

/// Public token-authenticated comment list for `/s/invite/{token}/comments`.
pub(crate) async fn list_invite_comments(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Query(query): Query<PrismCommentsQuery>,
) -> Response {
    let req_id = request_id::current();
    if !valid_invite_token_shape(&token) {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    let result: ApiResult = async {
        let limit = page_limit(query.limit)?;
        if query.version.is_some_and(|version| version <= 0) {
            return Err(invalid());
        }
        let Some((tenant, digest_hex)) = resolve_invite_tenant(&state, &token).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let mut tx = pool
            .begin_tenant(TenantId::from_uuid(tenant), None)
            .await
            .map_err(|_| internal())?;
        let Some((prism_id, version, email)) = invite_scope(tx.conn(), tenant, &digest_hex).await?
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if query.version.is_some_and(|requested| requested != version) {
            return Err(invalid());
        }
        let mut roots = fetch_roots(
            tx.conn(),
            tenant,
            prism_id,
            Some(version),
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
        let data = assemble_page(
            tx.conn(),
            tenant,
            prism_id,
            roots,
            Some(version),
            Some(&email),
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(PrismCommentsResponse {
            can_resolve: false,
            data,
            next_cursor,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

/// Public token-authenticated comment create for `/s/invite/{token}/comments`.
pub(crate) async fn create_invite_comment(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    payload: Result<Json<CreatePrismCommentRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let req_id = request_id::current();
    let req = match super::super::routes_prisms_billing::motion_body::parse_json(payload) {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    if !valid_invite_token_shape(&token) {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    let result: ApiResult = async {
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
        let Some((tenant, digest_hex)) = resolve_invite_tenant(&state, &token).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let mut tx = pool
            .begin_tenant(TenantId::from_uuid(tenant), None)
            .await
            .map_err(|_| internal())?;
        let Some((prism_id, invite_version, invite_email)) =
            invite_scope(tx.conn(), tenant, &digest_hex).await?
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let prism_kind: String = sqlx::query_scalar(
            "SELECT kind FROM prisms \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR SHARE",
        )
        .bind(tenant)
        .bind(prism_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let is_motion_prism = prism_kind == "motion";
        if req.version.is_some_and(|version| version != invite_version) {
            return Err(invalid());
        }
        let actor = format!("invite:{digest_hex}");

        if let Some(parent_id) = req.parent_id {
            let parent: Option<(Option<Uuid>,)> = sqlx::query_as(
                "SELECT parent_id FROM prism_comments \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND version = $4",
            )
            .bind(tenant)
            .bind(prism_id)
            .bind(parent_id)
            .bind(invite_version)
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
                   AND version = $4 FOR UPDATE",
            )
            .bind(tenant)
            .bind(prism_id)
            .bind(parent_id)
            .bind(invite_version)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            let Some((root_version, root_kind, root_anchor, root_revision)) = root else {
                return Err(ApiError::new(ErrorCode::NotFound));
            };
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
                Some(comment_scope(actor, prism_id, key, &payload)?)
            } else {
                None
            };
            if let Some(scope) = &scope
                && let Some(replay) = idempotency::begin(tx.conn(), tenant, scope).await?
            {
                return Ok(idempotency::replay_response(replay));
            }
            if is_motion_prism {
                crate::routes_prisms_billing::motion_gate::require_motion_capability(
                    agents_worker::motion::MotionCapability::Review,
                    TenantId::from_uuid(tenant),
                )?;
            }
            let new_revision = root_revision.checked_add(1).ok_or_else(internal)?;
            let updated = sqlx::query(
                "UPDATE prism_comments SET revision = $4, updated_at = now() \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
            )
            .bind(tenant)
            .bind(prism_id)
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
                 VALUES ($1, $2, $3, $4, $5, NULL, $6, $6, $7, $8, $9, 'open', 1)",
            )
            .bind(reply_id)
            .bind(tenant)
            .bind(prism_id)
            .bind(root_version)
            .bind(parent_id)
            .bind(&invite_email)
            .bind(&root_kind)
            .bind(&root_anchor)
            .bind(&body)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            let Some(record) = fetch_comment(tx.conn(), tenant, prism_id, reply_id).await? else {
                return Err(internal());
            };
            let mut grouped = fetch_placements(
                tx.conn(),
                tenant,
                prism_id,
                &[parent_id],
                Some(invite_version),
            )
            .await?;
            let placements: Vec<_> = grouped
                .remove(&parent_id)
                .unwrap_or_default()
                .into_iter()
                .map(sanitize_invite_placement)
                .collect();
            let projected = project_invite_records(tx.conn(), tenant, vec![record], &invite_email)
                .await?
                .into_iter()
                .next()
                .ok_or_else(internal)?;
            let dto = comment_dto(projected, placements);
            let body_value = serde_json::to_value(&dto).map_err(|_| internal())?;
            if let Some(scope) = &scope {
                idempotency::store(tx.conn(), tenant, scope, 201, &body_value).await?;
            }
            tx.commit().await.map_err(|_| internal())?;
            return Ok((StatusCode::CREATED, Json(body_value)).into_response());
        }

        if is_motion_prism && parsed_kind != "motion" {
            return Err(invalid());
        }
        if !is_motion_prism && parsed_kind == "motion" {
            return Err(invalid());
        }
        let motion = is_motion_prism;
        let (anchor_kind, anchor, scope) = if motion {
            let key = idem_key.ok_or_else(|| ApiError::new(ErrorCode::IdempotencyKeyRequired))?;
            let film =
                load_version_film(&state, tx.conn(), tenant, prism_id, invite_version).await?;
            let canonical = validate_motion_anchor(&film, &raw_anchor)?;
            let payload = json!({
                "version": invite_version,
                "parentId": Value::Null,
                "anchorKind": "motion",
                "anchor": canonical,
                "body": body,
            });
            let scope = comment_scope(actor, prism_id, key, &payload)?;
            ("motion", canonical, Some(scope))
        } else {
            (parsed_kind, raw_anchor, None)
        };
        if let Some(scope) = &scope
            && let Some(replay) = idempotency::begin(tx.conn(), tenant, scope).await?
        {
            return Ok(idempotency::replay_response(replay));
        }
        if motion {
            crate::routes_prisms_billing::motion_gate::require_motion_capability(
                agents_worker::motion::MotionCapability::Review,
                TenantId::from_uuid(tenant),
            )?;
        }
        let comment_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO prism_comments \
               (id, tenant_id, prism_id, version, parent_id, author_user_id, author_label, \
                author_email, anchor_kind, anchor_json, body, status, revision) \
             VALUES ($1, $2, $3, $4, NULL, NULL, $5, $5, $6, $7, $8, 'open', 1)",
        )
        .bind(comment_id)
        .bind(tenant)
        .bind(prism_id)
        .bind(invite_version)
        .bind(&invite_email)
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
                prism_id,
                comment_id,
                invite_version,
                &anchor,
                "original",
            )
            .await?;
        }
        let Some(record) = fetch_comment(tx.conn(), tenant, prism_id, comment_id).await? else {
            return Err(internal());
        };
        let mut grouped = fetch_placements(
            tx.conn(),
            tenant,
            prism_id,
            &[comment_id],
            Some(invite_version),
        )
        .await?;
        let placements: Vec<_> = grouped
            .remove(&comment_id)
            .unwrap_or_default()
            .into_iter()
            .map(sanitize_invite_placement)
            .collect();
        let projected = project_invite_records(tx.conn(), tenant, vec![record], &invite_email)
            .await?
            .into_iter()
            .next()
            .ok_or_else(internal)?;
        let dto = comment_dto(projected, placements);
        let body_value = serde_json::to_value(&dto).map_err(|_| internal())?;
        if let Some(scope) = &scope {
            idempotency::store(tx.conn(), tenant, scope, 201, &body_value).await?;
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::CREATED, Json(body_value)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
