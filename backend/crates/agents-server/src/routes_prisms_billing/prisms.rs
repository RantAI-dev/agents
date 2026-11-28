//! Prism CRUD, immutable versions, and 256-bit public share links.

use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, OrgUnitStore, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, PrismId, format_iso_utc};
use agents_mcp::jcs::sha256_hex;
use agents_prism::patching::apply_data_rid_patches;
use agents_prism::{ManifestFileEntry, PrismKind, build_manifest, generate_public_share_token};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Duration, Utc};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::dto::{
    CreatePrismRequest, CreatePrismVersionRequest, CreatePublicLinkRequest, ListQuery,
    PrismDetailDto, PrismDto, PrismVersionDto, PrismsPage, PublicLinkResponse,
};
use super::shared::{authenticate, authorize, tenant_tx};
use crate::AppState;
use crate::http::request_id;

fn prism_kind_str(kind: PrismKind) -> &'static str {
    match kind {
        PrismKind::Html => "html",
        PrismKind::React => "react",
        PrismKind::Markdown => "markdown",
        PrismKind::Mermaid => "mermaid",
        PrismKind::Svg => "svg",
        PrismKind::Deck => "deck",
        PrismKind::Code => "code",
    }
}

fn parse_prism_kind(value: &str) -> Option<PrismKind> {
    match value {
        "html" => Some(PrismKind::Html),
        "react" => Some(PrismKind::React),
        "markdown" => Some(PrismKind::Markdown),
        "mermaid" => Some(PrismKind::Mermaid),
        "svg" => Some(PrismKind::Svg),
        "deck" => Some(PrismKind::Deck),
        "code" => Some(PrismKind::Code),
        _ => None,
    }
}

fn prism_dto(
    id: Uuid,
    kind: String,
    title: String,
    latest_version: i32,
    created_at: DateTime<Utc>,
) -> PrismDto {
    PrismDto {
        id,
        kind,
        title,
        latest_version,
        created_at: format_iso_utc(created_at),
    }
}

#[utoipa::path(
    get,
    path = "/v1/prisms",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("cursor" = Option<Uuid>, Query, description = "Keyset cursor (last prism id)"),
        ("limit" = Option<i64>, Query, description = "Page size, capped at 200")
    ),
    responses(
        (status = 200, description = "Granted prisms in the caller's tenant", body = PrismsPage),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_prisms(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let units = match OrgUnitStore::user_org_unit_ancestors(&mut tx, principal.user_id).await {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let rows: Vec<(Uuid, String, String, i32, DateTime<Utc>)> = match sqlx::query_as(
        "SELECT p.id, p.kind, p.title, p.latest_version, p.created_at \
         FROM prisms p \
         WHERE p.tenant_id = $1 AND p.deleted_at IS NULL \
           AND ($2::uuid IS NULL OR p.id < $2::uuid) \
           AND EXISTS ( \
             SELECT 1 FROM resource_grants g \
             WHERE g.tenant_id = $1 AND g.resource_kind = 'prism' AND g.resource_id = p.id \
               AND ((g.principal_kind = 'user' AND g.principal_id = $3) \
                    OR g.principal_kind = 'tenant' \
                    OR (g.principal_kind = 'org_unit' AND g.principal_id = ANY($4))) \
           ) \
         ORDER BY p.id DESC LIMIT $5",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(query.cursor)
    .bind(principal.user_id.as_uuid())
    .bind(units)
    .bind(limit)
    .fetch_all(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let next_cursor = if i64::try_from(rows.len()).unwrap_or_default() == limit {
        rows.last().map(|row| row.0)
    } else {
        None
    };
    let data = rows
        .into_iter()
        .map(|(id, kind, title, version, created)| prism_dto(id, kind, title, version, created))
        .collect();
    match tx.commit().await {
        Ok(()) => Json(PrismsPage { data, next_cursor }).into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    post,
    path = "/v1/prisms",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreatePrismRequest,
    responses(
        (status = 200, description = "Prism and its immutable version 1", body = PrismDto),
        (status = 400, description = "Invalid manifest or title"),
        (status = 401, description = "Authentication required")
    )
)]
async fn create_prism(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreatePrismRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    if body.title.trim().is_empty() || body.title.chars().count() > 200 {
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    }
    let prism_uuid = Uuid::now_v7();
    let manifest = match build_manifest(
        PrismId::from_uuid(prism_uuid),
        principal.tenant_id,
        1,
        body.kind,
        body.entry_file,
        body.files,
    ) {
        Ok(value) => value,
        Err(err) => return ApiError::from(err).into_response(&req_id),
    };
    if manifest.files.is_empty() {
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    }
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let created = Utc::now();
    let inserted: Option<DateTime<Utc>> = match sqlx::query_scalar(
        "INSERT INTO prisms \
           (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, 1, $6, $6) RETURNING created_at",
    )
    .bind(prism_uuid)
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .bind(prism_kind_str(body.kind))
    .bind(body.title.trim())
    .bind(created)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if inserted.is_none() {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    if sqlx::query(
        "INSERT INTO prism_versions \
           (id, tenant_id, prism_id, version, manifest_object_key, content_sha256) \
         VALUES ($1, $2, $3, 1, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(principal.tenant_id.as_uuid())
    .bind(prism_uuid)
    .bind(manifest.s3_object_key())
    .bind(&manifest.content_sha256)
    .execute(tx.conn())
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    if RbacStore::upsert_resource_grant(
        &mut tx,
        "prism",
        prism_uuid,
        PrincipalKind::User,
        principal.user_id.as_uuid(),
        AccessLevel::Admin,
    )
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    match tx.commit().await {
        Ok(()) => Json(prism_dto(
            prism_uuid,
            prism_kind_str(body.kind).to_owned(),
            body.title.trim().to_owned(),
            1,
            created,
        ))
        .into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    get,
    path = "/v1/prisms/{id}",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Prism UUID v7")),
    responses(
        (status = 200, description = "Prism and its immutable versions", body = PrismDetailDto),
        (status = 404, description = "Missing, ungranted, or cross-tenant prism"),
        (status = 401, description = "Authentication required")
    )
)]
async fn get_prism(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let row: Option<(String, String, i32, DateTime<Utc>)> = match sqlx::query_as(
        "SELECT kind, title, latest_version, created_at FROM prisms \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some((kind, title, latest_version, created)) = row else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };
    if authorize(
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
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    let version_rows: Vec<(Uuid, i32, String, String, DateTime<Utc>)> = match sqlx::query_as(
        "SELECT id, version, manifest_object_key, content_sha256, created_at \
         FROM prism_versions WHERE tenant_id = $1 AND prism_id = $2 ORDER BY version DESC",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .fetch_all(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let versions = version_rows
        .into_iter()
        .map(|(vid, version, key, sha, at)| PrismVersionDto {
            id: vid,
            version,
            manifest_object_key: key,
            content_sha256: sha,
            created_at: format_iso_utc(at),
        })
        .collect();
    match tx.commit().await {
        Ok(()) => Json(PrismDetailDto {
            prism: prism_dto(id, kind, title, latest_version, created),
            versions,
        })
        .into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    post,
    path = "/v1/prisms/{id}/versions",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Prism UUID v7")),
    request_body = CreatePrismVersionRequest,
    responses(
        (status = 200, description = "New immutable prism version", body = PrismVersionDto),
        (status = 400, description = "Invalid manifest or patch"),
        (status = 404, description = "Missing, ungranted, or cross-tenant prism")
    )
)]
async fn create_prism_version(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreatePrismVersionRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let row: Option<(String, i32)> = match sqlx::query_as(
        "SELECT kind, latest_version FROM prisms \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some((kind, latest_version)) = row else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };
    if authorize(
        &mut tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: "prisms".to_owned(),
            permission: "prism.edit".to_owned(),
            resource_kind: "prism".to_owned(),
            resource_id: id,
            required_level: AccessLevel::Edit,
            target_org_unit_id: None,
        },
        ErrorCode::NotFound,
    )
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    let Some(kind) = parse_prism_kind(&kind) else {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    };
    let entry_file = body.entry_file.unwrap_or_else(|| "index.html".to_owned());
    let mut files = body.files.unwrap_or_default();
    if let Some(patch) = body.patch.as_ref() {
        let Some(base_html) = body.base_html.as_deref() else {
            return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
        };
        let patched = match apply_data_rid_patches(base_html, patch) {
            Ok(value) => value,
            Err(err) => return ApiError::from(err).into_response(&req_id),
        };
        files.retain(|entry| entry.path != entry_file);
        files.push(ManifestFileEntry {
            path: entry_file.clone(),
            content_type: "text/html".to_owned(),
            size_bytes: u64::try_from(patched.len()).unwrap_or_default(),
            sha256_hex: sha256_hex(&patched),
        });
    }
    if files.is_empty() {
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    }
    let Some(version) = latest_version.checked_add(1) else {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    };
    let Ok(version_u32) = u32::try_from(version) else {
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    };
    let manifest = match build_manifest(
        PrismId::from_uuid(id),
        principal.tenant_id,
        version_u32,
        kind,
        entry_file,
        files,
    ) {
        Ok(value) => value,
        Err(err) => return ApiError::from(err).into_response(&req_id),
    };
    let version_id = Uuid::now_v7();
    let created = Utc::now();
    if sqlx::query(
        "INSERT INTO prism_versions \
           (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(version_id)
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .bind(version)
    .bind(manifest.s3_object_key())
    .bind(&manifest.content_sha256)
    .bind(created)
    .execute(tx.conn())
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Conflict).into_response(&req_id);
    }
    if sqlx::query(
        "UPDATE prisms SET latest_version = $1, updated_at = now() \
         WHERE tenant_id = $2 AND id = $3 AND latest_version < $1",
    )
    .bind(version)
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .execute(tx.conn())
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    match tx.commit().await {
        Ok(()) => Json(PrismVersionDto {
            id: version_id,
            version,
            manifest_object_key: manifest.s3_object_key(),
            content_sha256: manifest.content_sha256,
            created_at: format_iso_utc(created),
        })
        .into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    post,
    path = "/v1/prisms/{id}/public-links",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Prism UUID v7")),
    request_body = CreatePublicLinkRequest,
    responses(
        (status = 200, description = "Opaque 256-bit public link; only its hash is stored", body = PublicLinkResponse),
        (status = 400, description = "Invalid TTL"),
        (status = 404, description = "Missing, ungranted, or cross-tenant prism")
    )
)]
async fn create_public_link(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreatePublicLinkRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let ttl = body.ttl_seconds.unwrap_or(3600).clamp(60, 604_800);
    let (token, hash) = generate_public_share_token();
    let expires_at = Utc::now().checked_add_signed(Duration::seconds(ttl));
    let version: i32 = {
        let mut tx = match tenant_tx(&state, &principal).await {
            Ok(value) => value,
            Err(err) => return err.into_response(&req_id),
        };
        let row: Option<i32> = match sqlx::query_scalar(
            "SELECT latest_version FROM prisms \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        {
            Ok(value) => value,
            Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
        };
        let Some(version) = row else {
            return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
        };
        // M6: Public internet publishing requires Admin level on the prism + audit trail.
        if authorize(
            &mut tx,
            &AuthzRequest {
                user_id: principal.user_id,
                feature_key: "prisms".to_owned(),
                permission: "prism.share".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: id,
                required_level: AccessLevel::Admin,
                target_org_unit_id: None,
            },
            ErrorCode::NotFound,
        )
        .await
        .is_err()
        {
            return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
        }
        // M8: Persist via narrow SECURITY DEFINER function inside TenantTx (zero maintenance pool).
        if sqlx::query("SELECT create_prism_public_link_for_app($1, $2, $3, $4)")
            .bind(hash.as_slice())
            .bind(id)
            .bind(version)
            .bind(expires_at)
            .execute(tx.conn())
            .await
            .is_err()
        {
            return ApiError::new(ErrorCode::Internal).into_response(&req_id);
        }
        if AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "prism.public_link.created".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: req_id.clone(),
                metadata: serde_json::json!({ "version": version }),
            },
        )
        .await
        .is_err()
        {
            return ApiError::new(ErrorCode::Internal).into_response(&req_id);
        }
        match tx.commit().await {
            Ok(()) => version,
            Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
        }
    };
    let url = format!(
        "{}/s/{token}",
        state.content_origin_base.trim_end_matches('/')
    );
    Json(PublicLinkResponse {
        token,
        url,
        version,
        expires_at: expires_at.map(format_iso_utc),
    })
    .into_response()
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_prisms))
        .routes(routes!(create_prism))
        .routes(routes!(get_prism))
        .routes(routes!(create_prism_version))
        .routes(routes!(create_public_link))
}
