//! Explicit caller authorization for assets. Tenant membership alone never grants access: source
//! scope, live project access and artifact-version authority are evaluated on every request.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::rbac::{AccessLevel, AuthzRequest};
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::dto::{AssetDto, internal};
use crate::AppState;
use crate::routes_kb_mcp::mcp_policy::is_tenant_admin;
use crate::routes_prisms_billing::shared::{authorize, tenant_tx};
use crate::routes_workspace::project_access::evaluate_project_access;

#[derive(Debug, Clone)]
pub(crate) struct AssetRecord {
    pub id: Uuid,
    pub label: String,
    pub role: String,
    pub origin_kind: String,
    pub status: String,
    pub failure_code: Option<String>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_by_user_id: Uuid,
    pub source_revision: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub(crate) struct RenditionRecord {
    pub mime: String,
    pub width: i32,
    pub height: i32,
    pub byte_size: i64,
    pub sha256: String,
    pub object_key: String,
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub(crate) struct SourceAccess {
    pub can_view: bool,
    pub can_place: bool,
    pub has_project_binding: bool,
    pub project_editable: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SourcePinImpact {
    pub asset_id: Option<Uuid>,
    pub live_pins: i64,
    pub prism_ids: Vec<Uuid>,
}

/// Parses an explicit source-deletion choice. `Some(true)` keeps disclosed saved renditions;
/// `Some(false)` revokes them everywhere; `None` means no choice was supplied.
pub(crate) fn parse_source_delete_choice(raw: Option<&str>) -> Result<Option<bool>, ApiError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "keep" => Ok(Some(true)),
        "revoke" => Ok(Some(false)),
        _ => Err(ApiError::invalid(vec![agents_kernel::FieldError::new(
            "assetPins",
            "invalid_value",
            "Choose `keep` or `revoke`.",
        )])),
    }
}

pub(crate) async fn source_pin_impact(
    tx: &mut TenantTx<'_>,
    source_kind: &str,
    source_id: Uuid,
) -> Result<SourcePinImpact, ApiError> {
    let tenant = tx.tenant_id().as_uuid();
    let asset_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM assets \
         WHERE tenant_id = $1 AND source_kind = $2 AND source_id = $3 AND source_revision = 1",
    )
    .bind(tenant)
    .bind(source_kind)
    .bind(source_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some(asset_id) = asset_id else {
        return Ok(SourcePinImpact::default());
    };
    let rows: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT p.prism_id, count(*) \
         FROM prism_version_assets p \
         JOIN assets a ON a.tenant_id = p.tenant_id AND a.id = p.asset_id \
         JOIN asset_renditions r ON r.tenant_id = p.tenant_id AND r.id = p.rendition_id \
         WHERE p.tenant_id = $1 AND p.asset_id = $2 \
           AND a.revoked_at IS NULL AND r.revoked_at IS NULL \
         GROUP BY p.prism_id ORDER BY p.prism_id",
    )
    .bind(tenant)
    .bind(asset_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let live_pins = rows.iter().map(|(_, count)| *count).sum();
    Ok(SourcePinImpact {
        asset_id: Some(asset_id),
        live_pins,
        prism_ids: rows.into_iter().map(|(prism_id, _)| prism_id).collect(),
    })
}

type AssetRow = (
    Uuid,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<DateTime<Utc>>,
    Uuid,
    i32,
    DateTime<Utc>,
    DateTime<Utc>,
);
type RenditionRow = (String, i32, i32, i64, String, String, Option<DateTime<Utc>>);

pub(crate) async fn load_asset(
    tx: &mut TenantTx<'_>,
    asset_id: Uuid,
) -> Result<Option<AssetRecord>, ApiError> {
    let row: Option<AssetRow> = sqlx::query_as(
        "SELECT id, label, role, origin_kind, status, failure_code, revoked_at, \
                created_by_user_id, source_revision, created_at, updated_at \
         FROM assets WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(asset_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(row.map(
        |(
            id,
            label,
            role,
            origin_kind,
            status,
            failure_code,
            revoked_at,
            created_by_user_id,
            source_revision,
            created_at,
            updated_at,
        )| AssetRecord {
            id,
            label,
            role,
            origin_kind,
            status,
            failure_code,
            revoked_at,
            created_by_user_id,
            source_revision,
            created_at,
            updated_at,
        },
    ))
}

pub(crate) async fn load_rendition(
    tx: &mut TenantTx<'_>,
    asset_id: Uuid,
    variant: &str,
) -> Result<Option<RenditionRecord>, ApiError> {
    let row: Option<RenditionRow> = sqlx::query_as(
        "SELECT mime, width, height, byte_size, sha256, object_key, revoked_at \
             FROM asset_renditions \
             WHERE tenant_id = $1 AND asset_id = $2 AND variant = $3 \
             ORDER BY normalization_revision DESC, id DESC LIMIT 1",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(asset_id)
    .bind(variant)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(row.map(
        |(mime, width, height, byte_size, sha256, object_key, revoked_at)| RenditionRecord {
            mime,
            width,
            height,
            byte_size,
            sha256,
            object_key,
            revoked_at,
        },
    ))
}

pub(crate) async fn source_access(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    asset_id: Uuid,
) -> Result<SourceAccess, ApiError> {
    let tenant = tx.tenant_id().as_uuid();
    let user = principal.user_id.as_uuid();
    let chat_uses: Vec<String> = sqlx::query_scalar(
        "SELECT b.allowed_use FROM asset_bindings b \
         JOIN chat_sessions s ON s.tenant_id = b.tenant_id AND s.id = b.chat_id \
         WHERE b.tenant_id = $1 AND b.asset_id = $2 AND b.scope_kind = 'chat_message' \
           AND b.revoked_at IS NULL AND s.user_id = $3 AND s.deleted_at IS NULL \
           AND NOT s.is_incognito AND (s.expires_at IS NULL OR s.expires_at > now())",
    )
    .bind(tenant)
    .bind(asset_id)
    .bind(user)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let project_rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT b.project_id, b.allowed_use FROM asset_bindings b \
         JOIN projects p ON p.tenant_id = b.tenant_id AND p.id = b.project_id \
         WHERE b.tenant_id = $1 AND b.asset_id = $2 AND b.scope_kind = 'project' \
           AND b.revoked_at IS NULL AND p.deleted_at IS NULL",
    )
    .bind(tenant)
    .bind(asset_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let mut project_views = Vec::new();
    let mut has_any_project_binding = false;
    for (project_id, allowed_use) in project_rows {
        if let Some(access) = evaluate_project_access(tx, principal.user_id, project_id).await? {
            has_any_project_binding = true;
            if access.can_view {
                project_views.push((allowed_use, access.can_edit));
            }
        }
    }
    let can_view = !chat_uses.is_empty() || !project_views.is_empty();
    let can_place = chat_uses.iter().any(|use_kind| use_kind == "place")
        || project_views
            .iter()
            .any(|(use_kind, _)| use_kind == "place");
    let project_editable =
        !project_views.is_empty() && project_views.iter().all(|(_, can_edit)| *can_edit);
    Ok(SourceAccess {
        can_view,
        can_place,
        has_project_binding: has_any_project_binding || !project_views.is_empty(),
        project_editable,
    })
}

pub(crate) fn live(asset: &AssetRecord) -> bool {
    asset.revoked_at.is_none() && asset.status != "revoked"
}

/// Reads one normalized rendition after repeating the asset service's live/status/entitlement
/// checks. Thumbnails and the legacy generation output route share this exact path.
///
/// # Errors
/// Returns `404` for missing, processing, failed, revoked or unauthorized assets/renditions.
pub(crate) async fn read_authorized_rendition(
    state: &AppState,
    principal: &Principal,
    asset_id: Uuid,
    variant: &str,
) -> Result<(String, Vec<u8>), ApiError> {
    let rendition = {
        let mut tx = tenant_tx(state, principal).await?;
        let asset = load_asset(&mut tx, asset_id)
            .await?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        if !live(&asset) || asset.status != "ready" {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let access = source_access(&mut tx, principal, asset_id).await?;
        if !access.can_view {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let rendition = load_rendition(&mut tx, asset_id, variant)
            .await?
            .filter(|rendition| rendition.revoked_at.is_none())
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        tx.commit().await.map_err(|_| internal())?;
        rendition
    };
    let bytes = state
        .storage
        .get(&rendition.object_key)
        .await
        .map_err(|error| {
            if error.code == ErrorCode::NotFound {
                ApiError::new(ErrorCode::NotFound)
            } else {
                internal()
            }
        })?;
    Ok((rendition.mime, bytes))
}

pub(crate) async fn asset_dto(
    tx: &mut TenantTx<'_>,
    asset: &AssetRecord,
    allowed_use: Option<String>,
) -> Result<AssetDto, ApiError> {
    let canonical = load_rendition(tx, asset.id, "canonical").await?;
    let has_thumbnail = load_rendition(tx, asset.id, "thumbnail")
        .await?
        .is_some_and(|rendition| rendition.revoked_at.is_none());
    let revoked = !live(asset);
    let canonical = canonical.filter(|rendition| rendition.revoked_at.is_none() && !revoked);
    Ok(AssetDto {
        id: asset.id,
        label: asset.label.clone(),
        role: asset.role.clone(),
        origin: asset.origin_kind.clone(),
        status: asset.status.clone(),
        mime_type: canonical.as_ref().map(|rendition| rendition.mime.clone()),
        width: canonical.as_ref().map(|rendition| rendition.width),
        height: canonical.as_ref().map(|rendition| rendition.height),
        byte_size: canonical.as_ref().map(|rendition| rendition.byte_size),
        sha256: canonical.as_ref().map(|rendition| rendition.sha256.clone()),
        allowed_use,
        failure_code: asset.failure_code.clone(),
        thumbnail_url: (has_thumbnail && !revoked && asset.status == "ready")
            .then(|| format!("/v1/assets/{}/thumbnail", asset.id)),
        created_at: format_iso_utc(asset.created_at),
        updated_at: format_iso_utc(asset.updated_at),
    })
}

pub(crate) async fn require_prism_version_view(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    prism_id: Uuid,
    version: i32,
) -> Result<(), ApiError> {
    authorize(
        tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: "prisms".to_owned(),
            permission: "prism.view".to_owned(),
            resource_kind: "prism".to_owned(),
            resource_id: prism_id,
            required_level: AccessLevel::View,
            target_org_unit_id: None,
        },
        ErrorCode::NotFound,
    )
    .await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS( \
           SELECT 1 FROM prisms p JOIN prism_versions v \
             ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
           WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL \
             AND v.version = $3)",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(prism_id)
    .bind(version)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    if exists {
        Ok(())
    } else {
        Err(ApiError::new(ErrorCode::NotFound))
    }
}

pub(crate) async fn caller_is_admin(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
) -> Result<bool, ApiError> {
    is_tenant_admin(tx, principal.user_id).await
}
