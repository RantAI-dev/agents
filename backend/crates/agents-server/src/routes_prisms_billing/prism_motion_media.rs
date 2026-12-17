//! Motion media routes: normalized stills and version posters for members and invitees (§7.5).

use agents_db::rbac::{AccessLevel, AuthzRequest};
use agents_kernel::{ApiError, ErrorCode, TenantId};
use agents_prism::{
    ValidateOptions, motion_poster_object_key, motion_still_object_key, validate_scene,
};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use sqlx::PgConnection;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::prism_invite_comments::{invite_scope, resolve_invite_tenant, valid_invite_token_shape};
use super::shared::{authenticate, authorize, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::internal;

fn png_response(bytes: Vec<u8>) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=604800"),
    );
    (StatusCode::OK, headers, bytes).into_response()
}

async fn load_still_sha(
    conn: &mut PgConnection,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
    asset_id: &str,
) -> Result<Option<String>, ApiError> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT p.kind, v.body_content \
         FROM prisms p \
         JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
           AND v.version = $3 \
         WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| internal())?;
    let Some((kind, body)) = row else {
        return Ok(None);
    };
    if kind != "motion" {
        return Ok(None);
    }
    let scene = validate_scene(body.as_bytes(), ValidateOptions { max_schema: 2 })
        .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
    if !scene.assets.iter().any(|asset| asset.id == asset_id) {
        return Ok(None);
    }
    agents_worker::motion::revalidate_version_files(conn, tenant, prism_id, version, &scene)
        .await
        .map_err(|err| match err {
            agents_worker::motion::MotionFileError::NotFound => ApiError::new(ErrorCode::NotFound),
            agents_worker::motion::MotionFileError::Internal => internal(),
        })?;
    let sha: Option<String> = sqlx::query_scalar(
        "SELECT sha256 FROM prism_motion_stills \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 AND asset_id = $4",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .bind(asset_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| internal())?;
    Ok(sha)
}

async fn load_poster_sha(
    conn: &mut PgConnection,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<Option<String>, ApiError> {
    let row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT p.kind, v.body_content, v.content_sha256 FROM prisms p \
         JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
           AND v.version = $3 \
         WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| internal())?;
    let Some((kind, body, content_sha)) = row else {
        return Ok(None);
    };
    if kind != "motion" {
        return Ok(None);
    }
    let scene = validate_scene(body.as_bytes(), ValidateOptions { max_schema: 2 })
        .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
    agents_worker::motion::revalidate_version_files(conn, tenant, prism_id, version, &scene)
        .await
        .map_err(|err| match err {
            agents_worker::motion::MotionFileError::NotFound => ApiError::new(ErrorCode::NotFound),
            agents_worker::motion::MotionFileError::Internal => internal(),
        })?;
    // The last verified proof remains viewable if the saved build later becomes unavailable.
    let sha: Option<String> = sqlx::query_scalar(
        "SELECT poster_sha256 FROM prism_motion_artifacts \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 \
           AND source_sha256 = $4 AND poster_sha256 IS NOT NULL",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .bind(&content_sha)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| internal())?;
    Ok(sha)
}

async fn load_frame_still(
    conn: &mut PgConnection,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<Option<(String, String)>, ApiError> {
    let row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT v.body_content, a.poster_sha256, a.engine_fingerprint \
         FROM prisms p \
         JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
           AND v.version = $3 \
         JOIN prism_motion_artifacts a ON a.tenant_id = v.tenant_id \
           AND a.prism_id = v.prism_id AND a.version = v.version \
         WHERE p.tenant_id = $1 AND p.id = $2 AND p.kind = 'motion' \
           AND p.deleted_at IS NULL AND a.state = 'ready' \
           AND a.poster_sha256 IS NOT NULL AND a.poster_width IS NOT NULL",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| internal())?;
    let Some((body, sha, fingerprint)) = row else {
        return Ok(None);
    };
    let scene = validate_scene(body.as_bytes(), ValidateOptions { max_schema: 2 })
        .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
    agents_worker::motion::revalidate_version_files(conn, tenant, prism_id, version, &scene)
        .await
        .map_err(|err| match err {
            agents_worker::motion::MotionFileError::NotFound => ApiError::new(ErrorCode::NotFound),
            agents_worker::motion::MotionFileError::Internal => internal(),
        })?;
    Ok(Some((sha, fingerprint)))
}

fn confirmed_frame_response(
    bytes: Vec<u8>,
    version: i32,
    frame: i64,
    engine_fingerprint: &str,
) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=604800"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("x-motion-version"),
        HeaderValue::from_str(&version.to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("")),
    );
    headers.insert(
        axum::http::HeaderName::from_static("x-motion-frame"),
        HeaderValue::from_str(&frame.to_string()).unwrap_or_else(|_| HeaderValue::from_static("")),
    );
    if let Ok(value) = HeaderValue::from_str(engine_fingerprint) {
        headers.insert(
            axum::http::HeaderName::from_static("x-motion-engine-fingerprint"),
            value,
        );
    }
    (StatusCode::OK, headers, bytes).into_response()
}

async fn fetch_object(state: &AppState, key: String) -> Result<Vec<u8>, ApiError> {
    match state.storage.get(&key).await {
        Ok(bytes) => Ok(bytes),
        Err(err) if err.code == ErrorCode::NotFound => Err(ApiError::new(ErrorCode::NotFound)),
        Err(_) => Err(internal()),
    }
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/versions/{version}/motion/stills/{assetId}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path), ("version" = i32, Path), ("assetId" = String, Path)
    ),
    responses(
        (status = 200, description = "Normalized PNG still for an asset of this version", body = Vec<u8>),
        (status = 401), (status = 404)
    )
)]
async fn get_motion_still(
    State(state): State<AppState>,
    Path((id, version, asset_id)): Path<(Uuid, i32, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &AuthzRequest {
                user_id: principal.user_id,
                feature_key: "prisms".to_owned(),
                permission: "prism.view".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: id,
                required_level: AccessLevel::View,
                target_org_unit_id: None,
            },
            ErrorCode::NotFound,
        )
        .await?;
        let sha = load_still_sha(tx.conn(), tenant, id, version, &asset_id).await?;
        tx.commit().await.map_err(|_| internal())?;
        let Some(sha) = sha else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let key = motion_still_object_key(&tenant.to_string(), &sha);
        let bytes = fetch_object(&state, key).await?;
        Ok(png_response(bytes))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/versions/{version}/motion/poster", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("version" = i32, Path)),
    responses(
        (status = 200, description = "Rendered PNG poster of this version", body = Vec<u8>),
        (status = 401), (status = 404)
    )
)]
async fn get_motion_poster(
    State(state): State<AppState>,
    Path((id, version)): Path<(Uuid, i32)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &AuthzRequest {
                user_id: principal.user_id,
                feature_key: "prisms".to_owned(),
                permission: "prism.view".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: id,
                required_level: AccessLevel::View,
                target_org_unit_id: None,
            },
            ErrorCode::NotFound,
        )
        .await?;
        let sha = load_poster_sha(tx.conn(), tenant, id, version).await?;
        tx.commit().await.map_err(|_| internal())?;
        let Some(sha) = sha else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let key = motion_poster_object_key(&tenant.to_string(), &sha);
        let bytes = fetch_object(&state, key).await?;
        Ok(png_response(bytes))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/versions/{version}/motion/frames/{frame}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path), ("version" = i32, Path),
        ("frame" = i64, Path, description = "Confirmed film frame number; only frame 0 has a stored proof still")
    ),
    responses(
        (status = 200, description = "Confirmed version-bound PNG still of frame 0, with X-Motion-Version and X-Motion-Frame headers", body = Vec<u8>),
        (status = 401), (status = 404)
    )
)]
async fn get_motion_frame(
    State(state): State<AppState>,
    Path((id, version, frame)): Path<(Uuid, i32, i64)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &AuthzRequest {
                user_id: principal.user_id,
                feature_key: "prisms".to_owned(),
                permission: "prism.view".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: id,
                required_level: AccessLevel::View,
                target_org_unit_id: None,
            },
            ErrorCode::NotFound,
        )
        .await?;
        if frame != 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let still = load_frame_still(tx.conn(), tenant, id, version).await?;
        tx.commit().await.map_err(|_| internal())?;
        let Some((sha, fingerprint)) = still else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let key = motion_poster_object_key(&tenant.to_string(), &sha);
        let bytes = fetch_object(&state, key).await?;
        Ok(confirmed_frame_response(
            bytes,
            version,
            frame,
            &fingerprint,
        ))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

async fn invite_media_base(
    state: &AppState,
    token: &str,
) -> Result<Option<(Uuid, Uuid, i32)>, ApiError> {
    if !valid_invite_token_shape(token) {
        return Ok(None);
    }
    let Some((tenant, digest_hex)) = resolve_invite_tenant(state, token).await? else {
        return Ok(None);
    };
    let Some(pool) = &state.db else {
        return Ok(None);
    };
    let mut tx = pool
        .begin_tenant(TenantId::from_uuid(tenant), None)
        .await
        .map_err(|_| internal())?;
    let scope = invite_scope(tx.conn(), tenant, &digest_hex).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(scope.map(|(prism_id, version, _email)| (tenant, prism_id, version)))
}

/// `GET /s/invite/{token}/motion/stills/{assetId}`: invited version's normalized PNG only.
pub(crate) async fn invite_motion_still(
    State(state): State<AppState>,
    Path((token, asset_id)): Path<(String, String)>,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let Some((tenant, prism_id, version)) = invite_media_base(&state, &token).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let mut tx = pool
            .begin_tenant(TenantId::from_uuid(tenant), None)
            .await
            .map_err(|_| internal())?;
        let sha = load_still_sha(tx.conn(), tenant, prism_id, version, &asset_id).await?;
        tx.commit().await.map_err(|_| internal())?;
        let Some(sha) = sha else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let key = motion_still_object_key(&tenant.to_string(), &sha);
        let bytes = fetch_object(&state, key).await?;
        Ok(png_response(bytes))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

/// `GET /s/invite/{token}/motion/poster`: invited version's poster only.
pub(crate) async fn invite_motion_poster(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let Some((tenant, prism_id, version)) = invite_media_base(&state, &token).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let mut tx = pool
            .begin_tenant(TenantId::from_uuid(tenant), None)
            .await
            .map_err(|_| internal())?;
        let sha = load_poster_sha(tx.conn(), tenant, prism_id, version).await?;
        tx.commit().await.map_err(|_| internal())?;
        let Some(sha) = sha else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let key = motion_poster_object_key(&tenant.to_string(), &sha);
        let bytes = fetch_object(&state, key).await?;
        Ok(png_response(bytes))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/motion/proposals/{proposalId}/stills/{assetId}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path), ("proposalId" = Uuid, Path), ("assetId" = String, Path)
    ),
    responses(
        (status = 200, description = "Normalized PNG still for a candidate asset", body = Vec<u8>),
        (status = 401), (status = 403), (status = 404)
    )
)]
async fn get_motion_proposal_still(
    State(state): State<AppState>,
    Path((id, proposal_id, asset_id)): Path<(Uuid, Uuid, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        super::motion_proposals::require_proposal_editor(&mut tx, principal.user_id, id).await?;
        let candidate: Option<String> = sqlx::query_scalar(
            "SELECT p.candidate_body FROM prism_motion_proposals p \
             JOIN prisms pr ON pr.tenant_id = p.tenant_id AND pr.id = p.prism_id \
               AND pr.deleted_at IS NULL AND pr.kind = 'motion' \
             WHERE p.tenant_id = $1 AND p.prism_id = $2 AND p.id = $3 \
               AND p.candidate_body IS NOT NULL",
        )
        .bind(tenant)
        .bind(id)
        .bind(proposal_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(candidate) = candidate else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let scene = validate_scene(candidate.as_bytes(), ValidateOptions { max_schema: 2 })
            .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
        if !scene.assets.iter().any(|asset| asset.id == asset_id) {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        agents_worker::motion::revalidate_proposal_files(
            tx.conn(),
            tenant,
            id,
            proposal_id,
            &scene,
        )
        .await
        .map_err(|err| match err {
            agents_worker::motion::MotionFileError::NotFound => ApiError::new(ErrorCode::NotFound),
            agents_worker::motion::MotionFileError::Internal => internal(),
        })?;
        let sha: Option<String> = sqlx::query_scalar(
            "SELECT sha256 FROM prism_motion_proposal_stills \
             WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3 AND asset_id = $4",
        )
        .bind(tenant)
        .bind(id)
        .bind(proposal_id)
        .bind(&asset_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let Some(sha) = sha else {
            if agents_worker::motion::MotionSwitches::from_env(tenant).proposals {
                super::prism_motion_post::schedule_proposal_artifacts(
                    state.clone(),
                    tenant,
                    id,
                    proposal_id,
                );
            }
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let key = motion_still_object_key(&tenant.to_string(), &sha);
        let bytes = fetch_object(&state, key).await?;
        Ok(png_response(bytes))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

/// `GET /s/invite/{token}/motion/frames/{frame}`: invited version's confirmed frame still only.
pub(crate) async fn invite_motion_frame(
    State(state): State<AppState>,
    Path((token, frame)): Path<(String, i64)>,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let Some((tenant, prism_id, version)) = invite_media_base(&state, &token).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if frame != 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let mut tx = pool
            .begin_tenant(TenantId::from_uuid(tenant), None)
            .await
            .map_err(|_| internal())?;
        let still = load_frame_still(tx.conn(), tenant, prism_id, version).await?;
        tx.commit().await.map_err(|_| internal())?;
        let Some((sha, fingerprint)) = still else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let key = motion_poster_object_key(&tenant.to_string(), &sha);
        let bytes = fetch_object(&state, key).await?;
        Ok(confirmed_frame_response(
            bytes,
            version,
            frame,
            &fingerprint,
        ))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(crate) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_motion_still))
        .routes(routes!(get_motion_poster))
        .routes(routes!(get_motion_frame))
        .routes(routes!(get_motion_proposal_still))
}
