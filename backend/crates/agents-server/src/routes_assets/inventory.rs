//! Asset inventory, details, thumbnails and impact reads (spec §7).

use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, Uri, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::access::{
    asset_dto, caller_is_admin, live, load_asset, read_authorized_rendition, source_access,
};
use super::cursor::{self, AssetFilter};
use super::dto::{
    AssetDto, AssetListQuery, AssetPage, AssetUsageDto, AssetUsagePrismDto, PrismVersionAssetDto,
    PrismVersionAssetPage, UpdateAssetRequest, internal, page_limit, validate_label, validate_role,
};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::project_access::require_project_access;

type AssetListRow = (
    Uuid,
    String,
    String,
    String,
    String,
    Option<String>,
    DateTime<Utc>,
    DateTime<Utc>,
    Option<String>,
    Option<i32>,
    Option<i32>,
    Option<i64>,
    Option<String>,
    bool,
);

fn escape_like(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn row_to_dto(row: AssetListRow) -> AssetDto {
    let (
        id,
        label,
        role,
        origin,
        status,
        failure_code,
        created_at,
        updated_at,
        mime_type,
        width,
        height,
        byte_size,
        sha256,
        reference_only,
    ) = row;
    let ready = status == "ready";
    AssetDto {
        id,
        label,
        role,
        origin,
        status,
        mime_type,
        width,
        height,
        byte_size,
        sha256,
        allowed_use: Some(if reference_only {
            "reference_only".to_owned()
        } else {
            "place".to_owned()
        }),
        failure_code,
        thumbnail_url: ready.then(|| format!("/v1/assets/{id}/thumbnail")),
        created_at: format_iso_utc(created_at),
        updated_at: format_iso_utc(updated_at),
    }
}

async fn list_scope_assets(
    tx: &mut agents_db::TenantTx<'_>,
    scope_kind: &str,
    scope_id: Uuid,
    query: &AssetListQuery,
) -> Result<AssetPage, ApiError> {
    let limit = page_limit(query.limit)?;
    let filter = AssetFilter::normalized(query.q.as_deref(), query.role.as_deref());
    let cursor_scope = format!("{scope_kind}:{scope_id}");
    let before = match query.cursor.as_deref() {
        Some(raw) if !raw.is_empty() => {
            let decoded = cursor::decode(&cursor_scope, &filter.fingerprint(), raw)?;
            Some(Uuid::parse_str(&decoded).map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?)
        }
        _ => None,
    };
    let pattern = filter
        .q
        .as_deref()
        .map(|needle| format!("%{}%", escape_like(needle)));
    let rows: Vec<AssetListRow> = sqlx::query_as(
        "SELECT a.id, a.label, a.role, a.origin_kind, a.status, a.failure_code, \
                a.created_at, a.updated_at, r.mime, r.width, r.height, r.byte_size, r.sha256, \
                EXISTS(SELECT 1 FROM asset_bindings bb \
                       WHERE bb.tenant_id = a.tenant_id AND bb.asset_id = a.id \
                         AND bb.revoked_at IS NULL AND bb.scope_kind = $2 \
                         AND ((bb.scope_kind = 'chat_message' AND bb.chat_id = $3) \
                           OR (bb.scope_kind = 'project' AND bb.project_id = $3)) \
                         AND bb.allowed_use = 'reference_only') AS reference_only \
         FROM assets a \
         LEFT JOIN LATERAL ( \
           SELECT rr.mime, rr.width, rr.height, rr.byte_size, rr.sha256 \
           FROM asset_renditions rr \
           WHERE rr.tenant_id = a.tenant_id AND rr.asset_id = a.id \
             AND rr.variant = 'canonical' AND rr.revoked_at IS NULL \
           ORDER BY rr.normalization_revision DESC, rr.id DESC LIMIT 1 \
         ) r ON true \
         WHERE a.tenant_id = $1 AND a.revoked_at IS NULL \
           AND a.status IN ('pending', 'ready') \
           AND EXISTS ( \
             SELECT 1 FROM asset_bindings b \
             WHERE b.tenant_id = a.tenant_id AND b.asset_id = a.id \
               AND b.revoked_at IS NULL AND b.scope_kind = $2 \
               AND ((b.scope_kind = 'chat_message' AND b.chat_id = $3) \
                 OR (b.scope_kind = 'project' AND b.project_id = $3))) \
           AND ($4::text IS NULL OR a.label ILIKE $4 ESCAPE '\\' OR a.role ILIKE $4 ESCAPE '\\') \
           AND ($5::text IS NULL OR a.role = $5) \
           AND ($6::uuid IS NULL OR a.id < $6) \
         ORDER BY a.id DESC LIMIT $7",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(scope_kind)
    .bind(scope_id)
    .bind(pattern.as_deref())
    .bind(filter.role.as_deref())
    .bind(before)
    .bind(limit.saturating_add(1))
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let limit_usize = usize::try_from(limit).unwrap_or(24);
    let has_more = rows.len() > limit_usize;
    let data: Vec<AssetDto> = rows.into_iter().take(limit_usize).map(row_to_dto).collect();
    let next_cursor = if has_more {
        data.last()
            .map(|last| {
                cursor::encode(
                    &format!("{scope_kind}:{scope_id}"),
                    &filter.fingerprint(),
                    &last.id.to_string(),
                )
            })
            .transpose()?
    } else {
        None
    };
    Ok(AssetPage { data, next_cursor })
}

#[utoipa::path(
    get,
    path = "/v1/chats/{id}/assets",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Chat session UUID v7"),
        ("q" = Option<String>, Query),
        ("role" = Option<String>, Query),
        ("cursor" = Option<String>, Query),
        ("limit" = Option<i64>, Query)
    ),
    responses(
        (status = 200, body = AssetPage),
        (status = 400),
        (status = 401),
        (status = 404)
    )
)]
async fn list_chat_assets(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<AssetListQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM chat_sessions \
             WHERE tenant_id = $1 AND id = $2 AND user_id = $3 AND deleted_at IS NULL \
               AND NOT is_incognito AND (expires_at IS NULL OR expires_at > now()))",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        if !exists {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let page = list_scope_assets(&mut tx, "chat_message", id, &query).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(page).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get,
    path = "/v1/projects/{id}/assets",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Project UUID v7"),
        ("q" = Option<String>, Query),
        ("role" = Option<String>, Query),
        ("cursor" = Option<String>, Query),
        ("limit" = Option<i64>, Query)
    ),
    responses(
        (status = 200, body = AssetPage),
        (status = 400),
        (status = 401),
        (status = 404)
    )
)]
async fn list_project_assets(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<AssetListQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        crate::routes_assets::registration::lazily_register_project_images(&state, &principal, id)
            .await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_project_access(&mut tx, principal.user_id, id, AccessLevel::View).await?;
        let page = list_scope_assets(&mut tx, "project", id, &query).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(page).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get,
    path = "/v1/assets/{id}",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Asset UUID v7")),
    responses(
        (status = 200, body = AssetDto),
        (status = 401),
        (status = 404)
    )
)]
async fn get_asset(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let asset = load_asset(&mut tx, id)
            .await?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        if !live(&asset) {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let access = source_access(&mut tx, &principal, id).await?;
        if !access.can_view {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let allowed_use = Some(if access.can_place {
            "place".to_owned()
        } else {
            "reference_only".to_owned()
        });
        let dto = asset_dto(&mut tx, &asset, allowed_use).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get,
    path = "/v1/assets/{id}/thumbnail",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Asset UUID v7")),
    responses(
        (status = 200, description = "Normalized PNG thumbnail bytes"),
        (status = 401),
        (status = 404)
    )
)]
async fn get_asset_thumbnail(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let (_mime, bytes) = read_authorized_rendition(&state, &principal, id, "thumbnail").await?;
        let mut response = Response::new(axum::body::Body::from(bytes));
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; sandbox"),
        );
        Ok(response)
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    patch,
    path = "/v1/assets/{id}",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Asset UUID v7")),
    request_body = UpdateAssetRequest,
    responses(
        (status = 200, body = AssetDto),
        (status = 400),
        (status = 401),
        (status = 403),
        (status = 404)
    )
)]
async fn patch_asset(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateAssetRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if body.label.is_none() && body.role.is_none() {
            return Err(ApiError::invalid(vec![agents_kernel::FieldError::new(
                "label",
                "required",
                "Provide a label or a role.",
            )]));
        }
        let label = body.label.as_deref().map(validate_label).transpose()?;
        if let Some(role) = body.role.as_deref() {
            validate_role(role)?;
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        let asset = load_asset(&mut tx, id)
            .await?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        if !live(&asset) {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let access = source_access(&mut tx, &principal, id).await?;
        if !access.can_view {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        if access.has_project_binding && !access.project_editable {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        sqlx::query(
            "UPDATE assets SET label = COALESCE($3, label), role = COALESCE($4, role), \
                               updated_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(label.as_deref())
        .bind(body.role.as_deref())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        let updated = load_asset(&mut tx, id)
            .await?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let allowed_use = Some(if access.can_place {
            "place".to_owned()
        } else {
            "reference_only".to_owned()
        });
        let dto = asset_dto(&mut tx, &updated, allowed_use).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get,
    path = "/v1/assets/{id}/usage",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Asset UUID v7")),
    responses(
        (status = 200, body = AssetUsageDto),
        (status = 401),
        (status = 403),
        (status = 404)
    )
)]
async fn get_asset_usage(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let asset = load_asset(&mut tx, id)
            .await?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let admin = caller_is_admin(&mut tx, &principal).await?;
        let owner = asset.created_by_user_id == principal.user_id.as_uuid();
        if !admin && !owner {
            let access = source_access(&mut tx, &principal, id).await?;
            return Err(ApiError::new(if access.can_view {
                ErrorCode::PermissionDenied
            } else {
                ErrorCode::NotFound
            }));
        }
        let tenant = principal.tenant_id.as_uuid();
        let chat_bindings: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM asset_bindings b \
             JOIN chat_sessions s ON s.tenant_id = b.tenant_id AND s.id = b.chat_id \
             WHERE b.tenant_id = $1 AND b.asset_id = $2 AND b.scope_kind = 'chat_message' \
               AND b.revoked_at IS NULL AND s.deleted_at IS NULL AND NOT s.is_incognito \
               AND (s.expires_at IS NULL OR s.expires_at > now())",
        )
        .bind(tenant)
        .bind(id)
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
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        let version_pins: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM prism_version_assets WHERE tenant_id = $1 AND asset_id = $2",
        )
        .bind(tenant)
        .bind(id)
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
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let dto = AssetUsageDto {
            asset_id: id,
            status: asset.status,
            chat_bindings,
            project_bindings,
            version_pins,
            affected_prisms: prism_rows
                .into_iter()
                .map(
                    |(prism_id, title, versions, latest_version)| AssetUsagePrismDto {
                        prism_id,
                        title,
                        versions,
                        latest_version,
                    },
                )
                .collect(),
        };
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get,
    path = "/v1/prisms/{id}/versions/{version}/assets",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Prism UUID v7"),
        ("version" = i32, Path, description = "Version number")
    ),
    responses(
        (status = 200, body = PrismVersionAssetPage),
        (status = 401),
        (status = 404)
    )
)]
async fn list_prism_version_assets(
    State(state): State<AppState>,
    Path((id, version)): Path<(Uuid, i32)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        super::access::require_prism_version_view(&mut tx, &principal, id, version).await?;
        type VersionAssetRow = (
            String,
            Option<Uuid>,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            i32,
            i32,
            String,
            String,
            serde_json::Value,
            bool,
        );
        let rows: Vec<VersionAssetRow> = sqlx::query_as(
            "SELECT p.handle, p.asset_id, a.label, a.role, a.origin_kind, p.mime, p.width, \
                    p.height, p.digest, p.allowed_use, p.placement, \
                    (p.built_in_revision IS NOT NULL \
                      OR (a.revoked_at IS NULL AND a.status <> 'revoked' AND r.revoked_at IS NULL)) \
             FROM prism_version_assets p \
             LEFT JOIN assets a ON a.tenant_id = p.tenant_id AND a.id = p.asset_id \
             LEFT JOIN asset_renditions r ON r.tenant_id = p.tenant_id AND r.id = p.rendition_id \
             WHERE p.tenant_id = $1 AND p.prism_id = $2 AND p.version = $3 \
             ORDER BY p.handle",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(version)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let data = rows
            .into_iter()
            .map(
                |(
                    handle,
                    asset_id,
                    label,
                    role,
                    origin,
                    mime_type,
                    width,
                    height,
                    digest,
                    allowed_use,
                    placement,
                    is_available,
                )| PrismVersionAssetDto {
                    handle: handle.clone(),
                    asset_id,
                    label: label.unwrap_or_else(|| handle.clone()),
                    role: role.unwrap_or_else(|| "icon".to_owned()),
                    origin: origin.unwrap_or_else(|| "built_in".to_owned()),
                    mime_type,
                    width,
                    height,
                    digest,
                    allowed_use,
                    placement,
                    is_available,
                },
            )
            .collect();
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(PrismVersionAssetPage {
            data,
            next_cursor: None,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[derive(Debug, Deserialize)]
struct VersionAssetMediaQuery {
    handle: String,
}

#[utoipa::path(
    get,
    path = "/v1/prisms/{id}/versions/{version}/assets/content",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Prism UUID v7"),
        ("version" = i32, Path, description = "Version number"),
        ("handle" = String, Query, description = "Pinned handle such as asset:a1 or icon:lucide/search")
    ),
    responses(
        (status = 200, description = "Approved normalized rendition bytes for this exact version", body = Vec<u8>),
        (status = 400),
        (status = 401),
        (status = 404)
    )
)]
async fn get_prism_version_asset_media(
    State(state): State<AppState>,
    Path((id, version)): Path<(Uuid, i32)>,
    Query(query): Query<VersionAssetMediaQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let handle = query.handle.trim();
        if handle.is_empty() || handle.len() > 160 {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let pin = {
            let mut tx = tenant_tx(&state, &principal).await?;
            super::access::require_prism_version_view(&mut tx, &principal, id, version).await?;
            let pins = super::render::load_version_pin_media(&mut tx, id, version).await?;
            tx.commit().await.map_err(|_| internal())?;
            pins.into_iter()
                .find(|pin| pin.handle == handle)
                .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?
        };
        if pin.allowed_use != "place" || !pin.live {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let (mime, bytes) = super::render::load_pin_media_bytes(&state.storage, &pin)
            .await
            .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
        let mut response = Response::new(axum::body::Body::from(bytes));
        let out_headers = response.headers_mut();
        let content_type = HeaderValue::from_str(&mime).map_err(|_| internal())?;
        out_headers.insert(header::CONTENT_TYPE, content_type);
        out_headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        out_headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        out_headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; sandbox"),
        );
        Ok(response)
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_chat_assets))
        .routes(routes!(list_project_assets))
        .routes(routes!(get_asset))
        .routes(routes!(get_asset_thumbnail))
        .routes(routes!(patch_asset))
        .routes(routes!(get_asset_usage))
        .routes(routes!(list_prism_version_assets))
        .routes(routes!(get_prism_version_asset_media))
}
