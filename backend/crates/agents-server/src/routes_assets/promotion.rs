//! Project promotion, project removal and global revocation (spec §3, §7).

use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use agents_storage::sha256_hex;
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::access::{caller_is_admin, live, load_asset, load_rendition, source_access};
use super::approval::{self, ConfirmFacts};
use super::dto::{AssetDto, PromoteAssetRequest, RevokeAssetRequest, internal};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::idempotency;
use crate::routes_prisms_billing::motion_body::parse_json;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::project_access::require_project_access;

const MAX_PROMOTED_SOURCE_BYTES: i64 = 10 * 1024 * 1024;

async fn project_has_asset_binding(
    tx: &mut TenantTx<'_>,
    project_id: Uuid,
    asset_id: Uuid,
) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS( \
           SELECT 1 FROM asset_bindings \
           WHERE tenant_id = $1 AND project_id = $2 AND asset_id = $3 \
             AND scope_kind = 'project')",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(project_id)
    .bind(asset_id)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())
}

pub(crate) async fn revoke_asset_tree(
    tx: &mut TenantTx<'_>,
    asset_id: Uuid,
) -> Result<(), ApiError> {
    let tenant = tx.tenant_id().as_uuid();
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "WITH RECURSIVE tree AS ( \
           SELECT id FROM assets WHERE tenant_id = $1 AND id = $2 \
           UNION ALL \
           SELECT a.id FROM assets a JOIN tree t ON a.parent_asset_id = t.id \
           WHERE a.tenant_id = $1 \
         ) SELECT id FROM tree",
    )
    .bind(tenant)
    .bind(asset_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    if ids.is_empty() {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    sqlx::query(
        "UPDATE assets SET status = 'revoked', revoked_at = COALESCE(revoked_at, now()), \
                           lease_until = NULL, updated_at = now() \
         WHERE tenant_id = $1 AND id = ANY($2)",
    )
    .bind(tenant)
    .bind(&ids)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    sqlx::query(
        "UPDATE asset_renditions SET revoked_at = COALESCE(revoked_at, now()), updated_at = now() \
         WHERE tenant_id = $1 AND asset_id = ANY($2)",
    )
    .bind(tenant)
    .bind(&ids)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    sqlx::query(
        "UPDATE asset_bindings SET revoked_at = COALESCE(revoked_at, now()), updated_at = now() \
         WHERE tenant_id = $1 AND asset_id = ANY($2) AND revoked_at IS NULL",
    )
    .bind(tenant)
    .bind(&ids)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(())
}

#[utoipa::path(
    post,
    path = "/v1/projects/{id}/assets",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Target project UUID v7"),
        ("Idempotency-Key" = String, Header, description = "Caller-generated idempotency key")
    ),
    request_body = PromoteAssetRequest,
    responses(
        (status = 201, body = AssetDto),
        (status = 400, description = "Missing Idempotency-Key or malformed request"),
        (status = 401),
        (status = 403),
        (status = 404),
        (status = 409, description = "Asset not ready, approval missing, or idempotency conflict"),
        (status = 413, description = "Source file exceeds the 10 MiB project cap")
    )
)]
async fn promote_project_asset(
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<PromoteAssetRequest>, JsonRejection>,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let body = parse_json(payload)?;
        let key = idempotency::optional_key(&headers)?
            .ok_or_else(|| ApiError::new(ErrorCode::IdempotencyKeyRequired))?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_project_access(&mut tx, principal.user_id, project_id, AccessLevel::Edit).await?;
        let payload_value = serde_json::to_value(&body).map_err(|_| internal())?;
        let scope = idempotency::Scope {
            actor: format!("user:{}", principal.user_id.as_uuid()),
            action: "asset.project.promote",
            resource: format!("project:{project_id}"),
            key,
            request_sha256: idempotency::request_hash(&payload_value)?,
        };
        if let Some(replay) =
            idempotency::begin(tx.conn(), principal.tenant_id.as_uuid(), &scope).await?
        {
            let replay_asset: Option<Uuid> = replay
                .body
                .get("id")
                .and_then(|value| value.as_str())
                .and_then(|value| Uuid::parse_str(value).ok());
            let Some(replay_asset) = replay_asset else {
                return Err(ApiError::new(ErrorCode::NotFound));
            };
            let live_asset = load_asset(&mut tx, replay_asset)
                .await?
                .is_some_and(|asset| live(&asset));
            let still_bound = project_has_asset_binding(&mut tx, project_id, replay_asset).await?;
            if !live_asset || !still_bound {
                return Err(ApiError::new(ErrorCode::NotFound));
            }
            return Ok(idempotency::replay_response(replay));
        }

        let source = load_asset(&mut tx, body.asset_id)
            .await?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        if !live(&source) {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let access = source_access(&mut tx, &principal, source.id).await?;
        if !access.can_view {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        if !access.can_place {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        if source.status == "failed" {
            return Err(ApiError::new(ErrorCode::UnsupportedMediaType)
                .message("This asset could not be verified for placement."));
        }
        if source.status != "ready" {
            return Err(
                ApiError::new(ErrorCode::Conflict).message("This asset is still being processed.")
            );
        }
        let source_byte_size: i64 = sqlx::query_scalar(
            "SELECT source_byte_size FROM assets WHERE tenant_id = $1 AND id = $2",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(source.id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        if source_byte_size > MAX_PROMOTED_SOURCE_BYTES {
            return Err(ApiError::new(ErrorCode::PayloadTooLarge));
        }
        let (audience_fingerprint, audience) =
            approval::project_audience(&mut tx, project_id).await?;
        let grant_count = audience
            .get("grantCount")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        let facts = ConfirmFacts::from_principal(
            &principal,
            "asset.promote",
            source.id,
            source.source_revision,
            format!("project:{project_id}"),
            audience_fingerprint,
            vec![("affectedArtifacts", 0), ("projectGrants", grant_count)],
            Vec::new(),
        );
        let details = json!({
            "audience": audience,
            "affectedArtifacts": { "count": 0, "prisms": [] },
            "impact": { "projectGrants": grant_count },
        });
        let now = chrono::Utc::now();
        if !approval::token_matches(&state, &facts, body.confirm_token.as_deref(), now) {
            return Err(approval::approval_required(&state, &facts, details, now));
        }
        let canonical = load_rendition(&mut tx, source.id, "canonical")
            .await?
            .filter(|rendition| rendition.revoked_at.is_none())
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let thumbnail = load_rendition(&mut tx, source.id, "thumbnail")
            .await?
            .filter(|rendition| rendition.revoked_at.is_none())
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let canonical_bytes = state
            .storage
            .get(&canonical.object_key)
            .await
            .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
        let thumbnail_bytes = state
            .storage
            .get(&thumbnail.object_key)
            .await
            .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
        if sha256_hex(&canonical_bytes) != canonical.sha256
            || sha256_hex(&thumbnail_bytes) != thumbnail.sha256
        {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("The stored rendition no longer matches its digest."));
        }

        let tenant = principal.tenant_id.as_uuid();
        let new_id = Uuid::now_v7();
        let canonical_key = format!("tenants/{tenant}/assets/{new_id}/canonical.png");
        let thumbnail_key = format!("tenants/{tenant}/assets/{new_id}/thumbnail.png");
        let staged = async {
            state
                .storage
                .put(&canonical_key, &canonical_bytes, &canonical.mime)
                .await?;
            if let Err(error) = state
                .storage
                .put(&thumbnail_key, &thumbnail_bytes, &thumbnail.mime)
                .await
            {
                let _ = state.storage.delete(&canonical_key).await;
                return Err(error);
            }
            Ok::<(), ApiError>(())
        }
        .await;
        staged?;

        let write = async {
            let created_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
                "INSERT INTO assets \
                   (id, tenant_id, created_by_user_id, origin_kind, source_kind, source_id, \
                    parent_asset_id, source_sha256, source_mime, source_byte_size, label, role, \
                    status) \
                 VALUES ($1, $2, $3, 'project', 'promotion', $1, $4, $5, $6, $7, $8, $9, 'ready') \
                 RETURNING created_at",
            )
            .bind(new_id)
            .bind(tenant)
            .bind(principal.user_id.as_uuid())
            .bind(source.id)
            .bind(&canonical.sha256)
            .bind(&canonical.mime)
            .bind(canonical.byte_size.saturating_add(thumbnail.byte_size))
            .bind(&source.label)
            .bind(&source.role)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
            sqlx::query(
                "INSERT INTO asset_renditions \
                   (id, tenant_id, asset_id, variant, normalization_revision, mime, width, height, \
                    byte_size, sha256, object_key) \
                 VALUES ($1, $2, $3, 'canonical', 1, $4, $5, $6, $7, $8, $9), \
                        ($10, $2, $3, 'thumbnail', 1, $11, $12, $13, $14, $15, $16)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant)
            .bind(new_id)
            .bind(&canonical.mime)
            .bind(canonical.width)
            .bind(canonical.height)
            .bind(canonical.byte_size)
            .bind(&canonical.sha256)
            .bind(&canonical_key)
            .bind(Uuid::now_v7())
            .bind(&thumbnail.mime)
            .bind(thumbnail.width)
            .bind(thumbnail.height)
            .bind(thumbnail.byte_size)
            .bind(&thumbnail.sha256)
            .bind(&thumbnail_key)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            sqlx::query(
                "INSERT INTO asset_bindings \
                   (id, tenant_id, asset_id, scope_kind, project_id, allowed_use, \
                    created_by_user_id) \
                 VALUES ($1, $2, $3, 'project', $4, 'place', $5)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant)
            .bind(new_id)
            .bind(project_id)
            .bind(principal.user_id.as_uuid())
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            let dto = AssetDto {
                id: new_id,
                label: source.label.clone(),
                role: source.role.clone(),
                origin: "project".to_owned(),
                status: "ready".to_owned(),
                mime_type: Some(canonical.mime.clone()),
                width: Some(canonical.width),
                height: Some(canonical.height),
                byte_size: Some(canonical.byte_size),
                sha256: Some(canonical.sha256.clone()),
                allowed_use: Some("place".to_owned()),
                failure_code: None,
                thumbnail_url: Some(format!("/v1/assets/{new_id}/thumbnail")),
                created_at: format_iso_utc(created_at),
                updated_at: format_iso_utc(created_at),
            };
            let response_value = serde_json::to_value(&dto).map_err(|_| internal())?;
            idempotency::store(
                tx.conn(),
                principal.tenant_id.as_uuid(),
                &scope,
                201,
                &response_value,
            )
            .await?;
            AuditStore::record(
                &mut tx,
                &AuditRecordInput {
                    actor_user_id: Some(principal.user_id),
                    action: "asset.promoted".to_owned(),
                    resource_kind: "asset".to_owned(),
                    resource_id: Some(new_id),
                    outcome: AuditOutcome::Allowed,
                    ip_addr: None,
                    request_id: req_id.clone(),
                    metadata: json!({
                        "projectId": project_id,
                        "sourceAssetId": source.id,
                    }),
                },
            )
            .await
            .map_err(|_| internal())?;
            Ok::<AssetDto, ApiError>(dto)
        }
        .await;
        let dto = match write {
            Ok(dto) => dto,
            Err(error) => {
                let _ = state.storage.delete(&canonical_key).await;
                let _ = state.storage.delete(&thumbnail_key).await;
                return Err(error);
            }
        };
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::CREATED, Json(dto)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete,
    path = "/v1/projects/{id}/assets/{assetId}",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Project UUID v7"),
        ("assetId" = Uuid, Path, description = "Project asset UUID v7")
    ),
    responses(
        (status = 204, description = "Project binding removed and derivatives revoked"),
        (status = 401),
        (status = 403),
        (status = 404)
    )
)]
async fn remove_project_asset(
    State(state): State<AppState>,
    Path((project_id, asset_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_project_access(&mut tx, principal.user_id, project_id, AccessLevel::Edit).await?;
        let asset = load_asset(&mut tx, asset_id)
            .await?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        if !project_has_asset_binding(&mut tx, project_id, asset.id).await? {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        revoke_asset_tree(&mut tx, asset_id).await?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "asset.project_removed".to_owned(),
                resource_kind: "asset".to_owned(),
                resource_id: Some(asset_id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: req_id.clone(),
                metadata: json!({ "projectId": project_id }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post,
    path = "/v1/assets/{id}/revoke",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Asset UUID v7")),
    request_body = RevokeAssetRequest,
    responses(
        (status = 204, description = "Delivery blocked everywhere and deletion queued"),
        (status = 401),
        (status = 403),
        (status = 404),
        (status = 409, description = "Impact confirmation missing")
    )
)]
async fn revoke_asset(
    State(state): State<AppState>,
    Path(asset_id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<RevokeAssetRequest>, JsonRejection>,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let body = match payload {
            Ok(Json(value)) => value,
            Err(_) => RevokeAssetRequest {
                confirm_token: None,
            },
        };
        let mut tx = tenant_tx(&state, &principal).await?;
        let asset = load_asset(&mut tx, asset_id)
            .await?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let admin = caller_is_admin(&mut tx, &principal).await?;
        let owner = asset.created_by_user_id == principal.user_id.as_uuid();
        if !admin && !owner {
            let access = source_access(&mut tx, &principal, asset_id).await?;
            return Err(ApiError::new(if access.can_view {
                ErrorCode::PermissionDenied
            } else {
                ErrorCode::NotFound
            }));
        }
        let tenant = principal.tenant_id.as_uuid();
        let pins: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM prism_version_assets WHERE tenant_id = $1 AND asset_id = $2",
        )
        .bind(tenant)
        .bind(asset_id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        let chat_bindings: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM asset_bindings b \
             JOIN chat_sessions s ON s.tenant_id = b.tenant_id AND s.id = b.chat_id \
             WHERE b.tenant_id = $1 AND b.asset_id = $2 AND b.scope_kind = 'chat_message' \
               AND b.revoked_at IS NULL AND s.deleted_at IS NULL AND NOT s.is_incognito \
               AND (s.expires_at IS NULL OR s.expires_at > now())",
        )
        .bind(tenant)
        .bind(asset_id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        let project_bindings: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM asset_bindings b \
             JOIN projects p ON p.tenant_id = b.tenant_id AND p.id = b.project_id \
             WHERE b.tenant_id = $1 AND b.asset_id = $2 AND b.scope_kind = 'project' \
               AND b.revoked_at IS NULL AND p.deleted_at IS NULL",
        )
        .bind(tenant)
        .bind(asset_id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        let prism_rows: Vec<(Uuid, String, Vec<i32>, i32)> = sqlx::query_as(
            "SELECT p.prism_id, pr.title, array_agg(DISTINCT p.version ORDER BY p.version), \
                    max(pr.latest_version) \
             FROM prism_version_assets p \
             JOIN prisms pr ON pr.tenant_id = p.tenant_id AND pr.id = p.prism_id \
             WHERE p.tenant_id = $1 AND p.asset_id = $2 \
             GROUP BY p.prism_id, pr.title ORDER BY p.prism_id",
        )
        .bind(tenant)
        .bind(asset_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let affected_ids: Vec<Uuid> = prism_rows.iter().map(|row| row.0).collect();
        let affected_count = i64::try_from(prism_rows.len()).unwrap_or(i64::MAX);
        let (audience_fingerprint, audience) = approval::asset_audience(&mut tx, asset_id).await?;
        let facts = ConfirmFacts::from_principal(
            &principal,
            "asset.revoke",
            asset.id,
            asset.source_revision,
            format!("asset:{asset_id}"),
            audience_fingerprint,
            vec![
                ("affectedPrisms", affected_count),
                ("chatBindings", chat_bindings),
                ("projectBindings", project_bindings),
                ("versionPins", pins),
            ],
            affected_ids,
        );
        let details = json!({
            "audience": audience,
            "impact": {
                "versionPins": pins,
                "chatBindings": chat_bindings,
                "projectBindings": project_bindings,
                "affectedPrisms": affected_count,
            },
            "affectedArtifacts": {
                "count": affected_count,
                "prisms": prism_rows
                    .iter()
                    .map(|(prism_id, title, versions, latest_version)| json!({
                        "prismId": prism_id,
                        "title": title,
                        "versions": versions,
                        "latestVersion": latest_version,
                    }))
                    .collect::<Vec<_>>(),
            },
        });
        let now = chrono::Utc::now();
        if !approval::token_matches(&state, &facts, body.confirm_token.as_deref(), now) {
            return Err(approval::approval_required(&state, &facts, details, now));
        }
        revoke_asset_tree(&mut tx, asset_id).await?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "asset.revoked".to_owned(),
                resource_kind: "asset".to_owned(),
                resource_id: Some(asset_id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: req_id.clone(),
                metadata: json!({}),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(promote_project_asset))
        .routes(routes!(remove_project_asset))
        .routes(routes!(revoke_asset))
}
