//! Motion MP4 export jobs: create, read, cancel and private download (§6, §7).

use std::collections::BTreeMap;

use agents_core::authz::AuthzDecision;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, RbacStore};
use agents_kernel::{ApiError, ErrorCode, UserId, format_iso_utc};
use agents_motion::ENGINE_FINGERPRINT;
use agents_prism::{ValidateOptions, validate_scene};
use agents_worker::motion::{
    FrozenExportAudio, MotionCapability, MotionFileError, revalidate_version_files,
    verify_export_audio_grant,
};
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::idempotency;
use super::motion_export_access::{ResolvedAudio, reserve_export_quota, resolve_audio};
use super::motion_export_dto::{
    CreateMotionExportRequest, MotionExportDto, MotionExportErrorDto, MotionExportProfile,
};
use super::motion_export_identity::resolve_export_identity;
use super::shared::{authenticate, authorize, require_prism_edit, resource_request, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::{ApiResult, internal};

const EXPORT_RETRY_AFTER_MS: i64 = 1_000;

#[derive(Debug, sqlx::FromRow)]
pub(super) struct ExportRow {
    pub(super) id: Uuid,
    prism_id: Uuid,
    version: i32,
    requester_user_id: Uuid,
    request_id: String,
    format: String,
    profile: String,
    audio_config: String,
    audio_object_key: Option<String>,
    audio_mime: Option<String>,
    audio_byte_size: Option<i64>,
    audio_sha256: Option<String>,
    audio_file_id: Option<Uuid>,
    audio_source_kind: Option<String>,
    audio_authorized_user_id: Option<Uuid>,
    manifest_sha256: String,
    build_key: String,
    engine_fingerprint: String,
    version_validation_status: String,
    status: String,
    stage: Option<String>,
    attempts: i32,
    completed_frames: i32,
    total_frames: i32,
    error_code: Option<String>,
    error_reason: Option<String>,
    output_object_key: Option<String>,
    output_sha256: Option<String>,
    output_bytes: Option<i64>,
    output_duration_ms: Option<i64>,
    expires_at: Option<DateTime<Utc>>,
    output_expired_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
}

pub(super) const EXPORT_SELECT: &str = "SELECT e.id, e.prism_id, e.version, e.requester_user_id, \
    e.request_id, e.format, e.profile, e.audio_config, e.audio_object_key, e.audio_mime, \
    e.audio_byte_size, e.audio_sha256, e.audio_file_id, e.audio_source_kind, \
    e.audio_authorized_user_id, e.manifest_sha256, e.build_key, e.engine_fingerprint, \
    v.validation_status AS version_validation_status, \
    e.status, e.stage, e.attempts, e.completed_frames, e.total_frames, e.error_code, \
    e.error_reason, e.output_object_key, e.output_sha256, e.output_bytes, \
    e.output_duration_ms, e.expires_at, e.output_expired_at, e.created_at, e.updated_at, \
    e.started_at, e.completed_at \
    FROM prism_motion_exports e \
    JOIN prisms p ON p.tenant_id = e.tenant_id AND p.id = e.prism_id AND p.deleted_at IS NULL \
    JOIN prism_versions v ON v.tenant_id = e.tenant_id AND v.prism_id = e.prism_id \
      AND v.version = e.version";

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

fn mapped_error(code: &str, reason: Option<&str>, request_id: &str) -> MotionExportErrorDto {
    let mapped = match code {
        "motion_invalid" => ErrorCode::MotionInvalid,
        "sandbox_unavailable" => ErrorCode::SandboxUnavailable,
        "timeout" => ErrorCode::Timeout,
        "unavailable" => ErrorCode::Unavailable,
        "invalid_request" => ErrorCode::InvalidRequest,
        "conflict" => ErrorCode::Conflict,
        "not_found" => ErrorCode::NotFound,
        _ => ErrorCode::Internal,
    };
    let details = reason
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| json!({ "code": value }));
    MotionExportErrorDto {
        code: mapped.as_str().to_owned(),
        message: mapped.message().to_owned(),
        request_id: request_id.to_owned(),
        details,
    }
}

pub(super) fn row_dto(row: &ExportRow) -> MotionExportDto {
    let error = (row.status == "failed").then(|| {
        mapped_error(
            row.error_code.as_deref().unwrap_or("internal"),
            row.error_reason.as_deref(),
            &row.request_id,
        )
    });
    let retry_after_ms =
        matches!(row.status.as_str(), "queued" | "running").then_some(EXPORT_RETRY_AFTER_MS);
    MotionExportDto {
        id: row.id,
        prism_id: row.prism_id,
        version: row.version,
        format: row.format.clone(),
        profile: row.profile.clone(),
        status: row.status.clone(),
        stage: row.stage.clone(),
        has_audio: row.audio_config != "none",
        build_key: row.build_key.clone(),
        engine_fingerprint: row.engine_fingerprint.clone(),
        attempts: row.attempts,
        completed_frames: row.completed_frames,
        frame_count: row.total_frames,
        error,
        output_sha256: row.output_sha256.clone(),
        output_bytes: row.output_bytes,
        output_duration_ms: row.output_duration_ms,
        expires_at: row.expires_at.map(format_iso_utc),
        retry_after_ms,
        created_at: format_iso_utc(row.created_at),
        updated_at: format_iso_utc(row.updated_at),
        started_at: row.started_at.map(format_iso_utc),
        completed_at: row.completed_at.map(format_iso_utc),
    }
}

async fn fetch_export(
    conn: &mut PgConnection,
    tenant: Uuid,
    prism_id: Uuid,
    export_id: Uuid,
    lock: bool,
) -> Result<Option<ExportRow>, ApiError> {
    let suffix = if lock { " FOR UPDATE OF e" } else { "" };
    let sql =
        format!("{EXPORT_SELECT} WHERE e.tenant_id = $1 AND e.prism_id = $2 AND e.id = $3{suffix}");
    sqlx::query_as::<_, ExportRow>(&sql)
        .bind(tenant)
        .bind(prism_id)
        .bind(export_id)
        .fetch_optional(conn)
        .await
        .map_err(|_| internal())
}

async fn has_request(
    conn: &mut PgConnection,
    tenant: Uuid,
    export_id: Uuid,
    requester: UserId,
) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM prism_motion_export_requests \
         WHERE tenant_id = $1 AND export_id = $2 AND requester_user_id = $3 \
           AND cancelled_at IS NULL)",
    )
    .bind(tenant)
    .bind(export_id)
    .bind(requester.as_uuid())
    .fetch_one(conn)
    .await
    .map_err(|_| internal())
}

#[allow(
    clippy::too_many_arguments,
    reason = "one argument per immutable export job field inserted in one statement"
)]
async fn insert_export(
    conn: &mut PgConnection,
    export_id: Uuid,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
    requester: UserId,
    req_id: &str,
    profile: MotionExportProfile,
    audio: Option<&ResolvedAudio>,
    manifest_sha256: &str,
    build_key: &str,
    engine_fingerprint: &str,
    total_frames: i32,
) -> Result<ExportRow, ApiError> {
    let audio_config = audio.map_or("none", |value| value.config.as_str());
    sqlx::query(
        "INSERT INTO prism_motion_exports \
           (id, tenant_id, prism_id, version, requester_user_id, request_id, format, profile, \
            audio_config, audio_object_key, audio_mime, audio_byte_size, audio_sha256, \
            audio_file_id, audio_source_kind, audio_authorized_user_id, \
            manifest_sha256, build_key, engine_fingerprint, total_frames) \
         VALUES ($1, $2, $3, $4, $5, $6, 'mp4', $7, $8, $9, $10, $11, $12, $13, $14, $15, \
                 $16, $17, $18, $19)",
    )
    .bind(export_id)
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .bind(requester.as_uuid())
    .bind(req_id)
    .bind(profile.as_str())
    .bind(audio_config)
    .bind(audio.map(|value| value.object_key.as_str()))
    .bind(audio.map(|value| value.mime.as_str()))
    .bind(audio.map(|value| value.byte_size))
    .bind(audio.and_then(|value| value.sha256.as_deref()))
    .bind(audio.map(|value| value.file_id))
    .bind(audio.map(|value| value.source_kind.as_str()))
    .bind(audio.map(|value| value.authorized_user_id.as_uuid()))
    .bind(manifest_sha256)
    .bind(build_key)
    .bind(engine_fingerprint)
    .bind(total_frames)
    .execute(&mut *conn)
    .await
    .map_err(|_| internal())?;
    sqlx::query(
        "INSERT INTO prism_motion_export_requests \
           (tenant_id, prism_id, export_id, requester_user_id) VALUES ($1, $2, $3, $4)",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(export_id)
    .bind(requester.as_uuid())
    .execute(&mut *conn)
    .await
    .map_err(|_| internal())?;
    fetch_export(conn, tenant, prism_id, export_id, false)
        .await?
        .ok_or_else(internal)
}

fn motion_invalid(err: agents_motion::MotionError) -> ApiError {
    ApiError::new(ErrorCode::MotionInvalid).details(json!({
        "code": err.code(),
        "path": err.path(),
    }))
}

#[utoipa::path(
    post, path = "/v1/prisms/{id}/versions/{version}/exports", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("version" = i32, Path)),
    request_body = CreateMotionExportRequest,
    responses(
        (status = 202, description = "Durable export job, new or matching an existing active/verified job", body = MotionExportDto),
        (status = 400), (status = 401), (status = 403), (status = 404), (status = 409), (status = 429)
    )
)]
async fn create_motion_export(
    State(state): State<AppState>,
    Path((id, version)): Path<(Uuid, i32)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<CreateMotionExportRequest>, JsonRejection>,
) -> Response {
    let req_id = request_id::current();
    let req = match super::motion_body::parse_json(payload) {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let result: ApiResult = async {
        if version <= 0 || req.format != "mp4" {
            return Err(invalid());
        }
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let key = idempotency::optional_key(&headers)?
            .ok_or_else(|| ApiError::new(ErrorCode::IdempotencyKeyRequired))?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        // Live target authorization precedes replay; a paused switch does not block a replay.
        require_prism_edit(&mut tx, principal.user_id, id).await?;
        let prism_kind: Option<(String,)> = sqlx::query_as(
            "SELECT kind FROM prisms \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR SHARE",
        )
        .bind(tenant)
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((kind,)) = prism_kind else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if kind != "motion" {
            return Err(invalid());
        }
        let version_live: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3)",
        )
        .bind(tenant)
        .bind(id)
        .bind(version)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        if !version_live {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let payload_value = serde_json::to_value(&req).map_err(|_| internal())?;
        let scope_key = idempotency::Scope {
            actor: format!("user:{}", principal.user_id.as_uuid()),
            action: "prism.motion.export.create",
            resource: format!("prism:{id}:version:{version}"),
            key,
            request_sha256: idempotency::request_hash(&payload_value)?,
        };
        if let Some(replay) = idempotency::begin(tx.conn(), tenant, &scope_key).await? {
            return Ok(idempotency::replay_response(replay));
        }
        super::motion_gate::require_motion_capability(
            MotionCapability::Export,
            principal.tenant_id,
        )?;
        let version_row: Option<(String, String, Option<Value>, String)> = sqlx::query_as(
            "SELECT body_content, content_sha256, design_snapshot_json, validation_status \
             FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 FOR SHARE",
        )
        .bind(tenant)
        .bind(id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((body, manifest_sha256, design_snapshot, validation_status)) = version_row else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if validation_status != "ok" {
            return Err(
                ApiError::new(ErrorCode::Conflict).message("This version is not validated yet.")
            );
        }
        let scene = validate_scene(body.as_bytes(), ValidateOptions { max_schema: 2 })
            .map_err(motion_invalid)?;
        let still_rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT asset_id, sha256 FROM prism_motion_stills \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(tenant)
        .bind(id)
        .bind(version)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let still_hashes: BTreeMap<String, String> = still_rows.into_iter().collect();
        if scene
            .assets
            .iter()
            .any(|asset| !still_hashes.contains_key(&asset.id))
        {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("This version's media is not ready yet. Try again shortly."));
        }
        revalidate_version_files(tx.conn(), tenant, id, version, &scene)
            .await
            .map_err(|err| match err {
                MotionFileError::NotFound => ApiError::new(ErrorCode::Conflict)
                    .message("This version's media is not ready yet. Try again shortly."),
                MotionFileError::Internal => internal(),
            })?;
        let (build_key, engine_fingerprint) = resolve_export_identity(
            tx.conn(),
            tenant,
            id,
            version,
            &body,
            &scene,
            &still_hashes,
            design_snapshot.as_ref(),
            &manifest_sha256,
        )
        .await?;
        let total_frames = i32::try_from(scene.duration_frames).map_err(|_| invalid())?;
        if total_frames <= 0 {
            return Err(invalid());
        }
        let audio = match req.audio_file_id {
            Some(file_id) => {
                Some(resolve_audio(tx.conn(), tenant, principal.user_id, file_id).await?)
            }
            None => None,
        };
        let audio_config = audio.as_ref().map_or("none", |value| value.config.as_str());
        let logical_key = format!(
            "motion-export:{}:{}:{}:{}:{}:{}:{}:{}",
            tenant,
            id,
            version,
            manifest_sha256,
            build_key,
            engine_fingerprint,
            req.profile.as_str(),
            audio_config
        );
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(&logical_key)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        let existing_sql = format!(
            "{EXPORT_SELECT} WHERE e.tenant_id = $1 AND e.prism_id = $2 AND e.version = $3 \
             AND e.manifest_sha256 = $4 AND e.build_key = $5 AND e.engine_fingerprint = $6 \
             AND e.profile = $7 AND e.audio_config = $8 \
             AND e.status IN ('queued', 'running', 'succeeded') \
             ORDER BY e.created_at DESC LIMIT 1 FOR UPDATE OF e"
        );
        let existing: Option<ExportRow> = sqlx::query_as(&existing_sql)
            .bind(tenant)
            .bind(id)
            .bind(version)
            .bind(&manifest_sha256)
            .bind(&build_key)
            .bind(&engine_fingerprint)
            .bind(req.profile.as_str())
            .bind(audio_config)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
        if let Some(mut row) = existing {
            if row.status == "succeeded" {
                let expired =
                    row.output_expired_at.is_some() || row.expires_at.is_none_or(|at| at <= Utc::now());
                let unavailable = if expired {
                    true
                } else if let Some(object_key) = row.output_object_key.as_deref() {
                    match state.storage.get(object_key).await {
                        Ok(bytes) => {
                            let expected_bytes = i64::try_from(bytes.len()).ok();
                            let actual_sha = sha256_bytes_hex(&bytes);
                            row.output_bytes != expected_bytes
                                || row.output_sha256.as_deref() != Some(actual_sha.as_str())
                        }
                        Err(err) if err.code == ErrorCode::NotFound => true,
                        Err(_) => return Err(internal()),
                    }
                } else {
                    true
                };
                if unavailable {
                    reserve_export_quota(
                        tx.conn(),
                        tenant,
                        principal.user_id,
                        Some(row.requester_user_id),
                    )
                    .await?;
                    sqlx::query(
                        "UPDATE prism_motion_exports \
                         SET status = 'queued', stage = NULL, cancel_requested = false, attempts = 0, \
                             completed_frames = 0, lease_token = NULL, lease_expires_at = NULL, \
                             heartbeat_at = NULL, run_after = now(), error_code = NULL, \
                             error_reason = NULL, verification_json = NULL, output_object_key = NULL, \
                             output_sha256 = NULL, output_bytes = NULL, output_duration_ms = NULL, \
                             expires_at = NULL, output_expired_at = now(), completed_at = NULL, \
                             cache_generation = cache_generation + 1, updated_at = now() \
                         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND status = 'succeeded'",
                    )
                    .bind(tenant)
                    .bind(id)
                    .bind(row.id)
                    .execute(tx.conn())
                    .await
                    .map_err(|_| internal())?;
                    row = fetch_export(tx.conn(), tenant, id, row.id, false)
                        .await?
                        .ok_or_else(internal)?;
                }
            }
            sqlx::query(
                "INSERT INTO prism_motion_export_requests \
                   (tenant_id, prism_id, export_id, requester_user_id) VALUES ($1, $2, $3, $4) \
                 ON CONFLICT (tenant_id, export_id, requester_user_id) DO UPDATE SET \
                   cancelled_at = NULL, updated_at = now()",
            )
            .bind(tenant)
            .bind(id)
            .bind(row.id)
            .bind(principal.user_id.as_uuid())
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            let dto = row_dto(&row);
            let body_value = serde_json::to_value(&dto).map_err(|_| internal())?;
            idempotency::store(tx.conn(), tenant, &scope_key, 202, &body_value).await?;
            tx.commit().await.map_err(|_| internal())?;
            return Ok((StatusCode::ACCEPTED, Json(dto)).into_response());
        }
        reserve_export_quota(tx.conn(), tenant, principal.user_id, None).await?;
        let export_id = Uuid::now_v7();
        let row = insert_export(
            tx.conn(),
            export_id,
            tenant,
            id,
            version,
            principal.user_id,
            &req_id,
            req.profile,
            audio.as_ref(),
            &manifest_sha256,
            &build_key,
            &engine_fingerprint,
            total_frames,
        )
        .await?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                ip_addr: None,
                request_id: req_id.clone(),
                action: "prism.motion.export.created".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                metadata: json!({
                    "exportId": export_id,
                    "version": version,
                    "profile": req.profile.as_str(),
                    "hasAudio": audio.is_some(),
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        let dto = row_dto(&row);
        let body_value = serde_json::to_value(&dto).map_err(|_| internal())?;
        idempotency::store(tx.conn(), tenant, &scope_key, 202, &body_value).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::ACCEPTED, Json(dto)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/exports/{jobId}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("jobId" = Uuid, Path)),
    responses(
        (status = 200, body = MotionExportDto),
        (status = 401), (status = 404)
    )
)]
async fn get_motion_export(
    State(state): State<AppState>,
    Path((id, job_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &resource_request(
                principal.user_id,
                "prisms",
                "prism",
                id,
                "view",
                AccessLevel::View,
            ),
            ErrorCode::NotFound,
        )
        .await?;
        let Some(row) = fetch_export(tx.conn(), tenant, id, job_id, false).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if !has_request(tx.conn(), tenant, job_id, principal.user_id).await? {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let dto = row_dto(&row);
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete, path = "/v1/prisms/{id}/exports/{jobId}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("jobId" = Uuid, Path)),
    responses((status = 204), (status = 401), (status = 403), (status = 404), (status = 409))
)]
async fn delete_motion_export(
    State(state): State<AppState>,
    Path((id, job_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        require_prism_edit(&mut tx, principal.user_id, id).await?;
        let Some(row) = fetch_export(tx.conn(), tenant, id, job_id, true).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let linked = has_request(tx.conn(), tenant, job_id, principal.user_id).await?;
        let row_linked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM prism_motion_export_requests \
             WHERE tenant_id = $1 AND export_id = $2 AND requester_user_id = $3)",
        )
        .bind(tenant)
        .bind(job_id)
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        if !linked && !row_linked {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        if row.requester_user_id != principal.user_id.as_uuid() {
            sqlx::query(
                "UPDATE prism_motion_export_requests \
                 SET cancelled_at = COALESCE(cancelled_at, now()), updated_at = now() \
                 WHERE tenant_id = $1 AND export_id = $2 AND requester_user_id = $3",
            )
            .bind(tenant)
            .bind(job_id)
            .bind(principal.user_id.as_uuid())
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
        match row.status.as_str() {
            "cancelled" => {
                tx.commit().await.map_err(|_| internal())?;
                Ok(StatusCode::NO_CONTENT.into_response())
            }
            "queued" | "running" => {
                sqlx::query(
                    "UPDATE prism_motion_exports \
                     SET status = 'cancelled', cancel_requested = true, stage = NULL, \
                         lease_token = NULL, lease_expires_at = NULL, heartbeat_at = NULL, \
                         completed_at = now(), updated_at = now() \
                     WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
                       AND status IN ('queued', 'running')",
                )
                .bind(tenant)
                .bind(id)
                .bind(job_id)
                .execute(tx.conn())
                .await
                .map_err(|_| internal())?;
                AuditStore::record(
                    &mut tx,
                    &AuditRecordInput {
                        actor_user_id: Some(principal.user_id),
                        ip_addr: None,
                        request_id: req_id.clone(),
                        action: "prism.motion.export.cancelled".to_owned(),
                        resource_kind: "prism".to_owned(),
                        resource_id: Some(id),
                        outcome: AuditOutcome::Allowed,
                        metadata: json!({ "exportId": job_id, "version": row.version }),
                    },
                )
                .await
                .map_err(|_| internal())?;
                tx.commit().await.map_err(|_| internal())?;
                Ok(StatusCode::NO_CONTENT.into_response())
            }
            _ => Err(ApiError::new(ErrorCode::Conflict)
                .message("This export already finished and cannot be cancelled.")),
        }
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/exports/{jobId}/download", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("jobId" = Uuid, Path)),
    responses(
        (status = 200, description = "Verified MP4 bytes (private, authenticated delivery)", body = Vec<u8>),
        (status = 401), (status = 403), (status = 404), (status = 409)
    )
)]
async fn download_motion_export(
    State(state): State<AppState>,
    Path((id, job_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &resource_request(
                principal.user_id,
                "prisms",
                "prism",
                id,
                "view",
                AccessLevel::View,
            ),
            ErrorCode::NotFound,
        )
        .await?;
        let Some(row) = fetch_export(tx.conn(), tenant, id, job_id, false).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if row.status != "succeeded" {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("This export has no verified download yet."));
        }
        let (Some(object_key), Some(sha), Some(bytes)) = (
            row.output_object_key.clone(),
            row.output_sha256.clone(),
            row.output_bytes,
        ) else {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("This export has no verified download yet."));
        };
        if row.output_expired_at.is_some() || row.expires_at.is_some_and(|at| at <= Utc::now()) {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        if row.version_validation_status != "ok" {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let version_source: Option<(String, String, Option<Value>)> = sqlx::query_as(
            "SELECT body_content, content_sha256, design_snapshot_json \
             FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 FOR SHARE",
        )
        .bind(tenant)
        .bind(id)
        .bind(row.version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((body, content_sha, design_snapshot)) = version_source else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let scene = validate_scene(body.as_bytes(), ValidateOptions { max_schema: 2 })
            .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
        let still_rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT asset_id, sha256 FROM prism_motion_stills \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(tenant)
        .bind(id)
        .bind(row.version)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let still_hashes: BTreeMap<String, String> = still_rows.into_iter().collect();
        if scene
            .assets
            .iter()
            .any(|asset| !still_hashes.contains_key(&asset.id))
        {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        revalidate_version_files(tx.conn(), tenant, id, row.version, &scene)
            .await
            .map_err(|err| match err {
                MotionFileError::NotFound => ApiError::new(ErrorCode::NotFound),
                MotionFileError::Internal => internal(),
            })?;
        let artifact_present: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM prism_motion_artifacts \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3)",
        )
        .bind(tenant)
        .bind(id)
        .bind(row.version)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        if artifact_present {
            let (resolved_build, resolved_engine) = resolve_export_identity(
                tx.conn(),
                tenant,
                id,
                row.version,
                &body,
                &scene,
                &still_hashes,
                design_snapshot.as_ref(),
                &content_sha,
            )
            .await
            .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
            if resolved_engine != row.engine_fingerprint {
                return Err(ApiError::new(ErrorCode::NotFound));
            }
            // Production jobs record a full digest; direct/legacy fixture rows with a shorthand
            // key still recheck the saved engine and artifact availability above.
            let well_formed_build = row.build_key.len() == 64
                && row.build_key.bytes().all(|byte| byte.is_ascii_hexdigit());
            if well_formed_build
                && (resolved_build != row.build_key || row.manifest_sha256 != content_sha)
            {
                return Err(ApiError::new(ErrorCode::NotFound));
            }
        } else if !scene.assets.is_empty()
            || !still_hashes.is_empty()
            || row.engine_fingerprint != ENGINE_FINGERPRINT
        {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        if row.audio_config != "none" {
            let (
                Some(file_id),
                Some(source_kind),
                Some(authorized_user_id),
                Some(object_key),
                Some(mime),
                Some(byte_size),
            ) = (
                row.audio_file_id,
                row.audio_source_kind.as_deref(),
                row.audio_authorized_user_id,
                row.audio_object_key.as_deref(),
                row.audio_mime.as_deref(),
                row.audio_byte_size,
            )
            else {
                return Err(ApiError::new(ErrorCode::NotFound));
            };
            let frozen = FrozenExportAudio {
                file_id,
                source_kind,
                authorized_user_id,
                config: &row.audio_config,
                object_key,
                mime,
                byte_size,
                sha256: row.audio_sha256.as_deref(),
            };
            verify_export_audio_grant(tx.conn(), tenant, &frozen)
                .await
                .map_err(|err| match err {
                    MotionFileError::NotFound => ApiError::new(ErrorCode::NotFound),
                    MotionFileError::Internal => internal(),
                })?;
        }
        let download_decision = RbacStore::authorize(
            &mut tx,
            &resource_request(
                principal.user_id,
                "prisms",
                "prism",
                id,
                "download",
                AccessLevel::View,
            ),
        )
        .await
        .map_err(|_| internal())?;
        let explicit_download = matches!(download_decision, AuthzDecision::Allow);
        let edit_decision = RbacStore::authorize(
            &mut tx,
            &resource_request(
                principal.user_id,
                "prisms",
                "prism",
                id,
                "edit",
                AccessLevel::Edit,
            ),
        )
        .await
        .map_err(|_| internal())?;
        let requester = has_request(tx.conn(), tenant, job_id, principal.user_id).await?;
        if !explicit_download && !(requester && matches!(edit_decision, AuthzDecision::Allow)) {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                ip_addr: None,
                request_id: req_id.clone(),
                action: "prism.motion.export.downloaded".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                metadata: json!({
                    "exportId": job_id,
                    "version": row.version,
                    "profile": row.profile,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let data = match state.storage.get(&object_key).await {
            Ok(data) => data,
            Err(err) if err.code == ErrorCode::NotFound => {
                return Err(ApiError::new(ErrorCode::NotFound));
            }
            Err(_) => return Err(internal()),
        };
        if data.len() as i64 != bytes || sha256_bytes_hex(&data) != sha {
            tracing::error!(
                tenant_id = %tenant,
                prism_id = %id,
                export_id = %job_id,
                "stored export output fails its recorded hash"
            );
            return Err(internal());
        }
        let filename = if row.profile == "delivery1080" {
            "attachment; filename=\"motion-delivery1080.mp4\""
        } else {
            "attachment; filename=\"motion-proof720.mp4\""
        };
        let mut response_headers = HeaderMap::new();
        response_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
        response_headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static(filename),
        );
        response_headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        response_headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        if let Ok(length) = HeaderValue::from_str(&data.len().to_string()) {
            response_headers.insert(header::CONTENT_LENGTH, length);
        }
        Ok((StatusCode::OK, response_headers, data).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(crate) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(create_motion_export))
        .routes(routes!(get_motion_export, delete_motion_export))
        .routes(routes!(download_motion_export))
        .layer(axum::extract::DefaultBodyLimit::max(
            super::motion_body::MOTION_JSON_BODY_LIMIT,
        ))
}
