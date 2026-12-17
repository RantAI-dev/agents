//! Explicit Motion re-pin: editor-only, audited, with required Idempotency-Key replay after live
//! authorization of the actor, Prism, root and target version (§5, §6).

use agents_core::authz::AuthzDecision;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_kernel::{ApiError, ErrorCode, UserId};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{PrismCommentPlacementDto, PutPrismCommentPlacementRequest};
use super::idempotency;
use super::prism_comment_motion::{load_version_film, validate_motion_anchor};
use super::prism_comment_support::{invalid, placement_dto, require_live_prism};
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
    put, path = "/v1/prisms/{id}/comments/{rootId}/placements/{version}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path),
        ("rootId" = Uuid, Path),
        ("version" = i32, Path),
        ("Idempotency-Key" = String, Header, description = "Scopes replay of one placement re-pin")
    ),
    request_body = PutPrismCommentPlacementRequest,
    responses(
        (status = 200, body = PrismCommentPlacementDto),
        (status = 400, description = "Invalid request or missing Idempotency-Key"),
        (status = 401), (status = 403), (status = 404), (status = 409)
    )
)]
pub(crate) async fn put_prism_comment_placement(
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
        let target_exists: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(tenant)
        .bind(id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        if target_exists.is_none() {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let key = idempotency::optional_key(&headers)?
            .ok_or_else(|| ApiError::new(ErrorCode::IdempotencyKeyRequired))?;
        let scope = idempotency::Scope {
            actor: format!("user:{}", principal.user_id.as_uuid()),
            action: "prism.comment.placement.update",
            resource: format!("prism:{id}:comment:{root_id}:placement:{version}"),
            key,
            request_sha256: idempotency::request_hash(&json!({
                "rootId": root_id,
                "version": version,
                "anchor": raw_anchor,
                "expectedPlacementRevision": expected,
            }))?,
        };
        if let Some(replay) = idempotency::begin(tx.conn(), tenant, &scope).await? {
            return Ok(idempotency::replay_response(replay));
        }
        super::motion_gate::require_motion_review_if_motion(tx.conn(), principal.tenant_id, id)
            .await?;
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
            if anchor != root_anchor || existing_state.is_some_and(|state| state != "exact")
            {
                return Err(invalid());
            }
            let provenance = existing
                .as_ref()
                .map_or_else(
                    || json!({"source": "original", "actorUserId": Value::Null}),
                    |(_, _, value)| value.clone(),
                );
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
        let body_value = serde_json::to_value(placement_dto(
            version,
            returned_anchor,
            returned_state,
            placement_revision,
            returned_provenance,
            updated_at,
        ))
        .map_err(|_| internal())?;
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
        idempotency::store(tx.conn(), tenant, &scope, 200, &body_value).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::OK, Json(body_value)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(crate) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(put_prism_comment_placement))
        .layer(axum::extract::DefaultBodyLimit::max(
            super::motion_body::MOTION_JSON_BODY_LIMIT,
        ))
}
