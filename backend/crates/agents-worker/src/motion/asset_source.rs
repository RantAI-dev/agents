//! Shared-asset authorization for Motion scene files and revisions.

use sqlx::PgConnection;
use uuid::Uuid;

use super::files::{
    AuthorizedMotionFile, DispatchFileError, MotionFileError, MotionFileUse, normalize_sha256,
    project_viewable,
};

pub(super) async fn asset_source_exists(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    asset_id: Uuid,
) -> Result<bool, DispatchFileError> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assets WHERE tenant_id = $1 AND id = $2)")
        .bind(tenant_id)
        .bind(asset_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(|_| DispatchFileError::Internal)
}

async fn asset_placeable_for_actor(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    asset_id: Uuid,
) -> Result<bool, DispatchFileError> {
    let chat_ok: bool = sqlx::query_scalar("SELECT asset_chat_binding_placeable($1, $2, $3)")
        .bind(tenant_id)
        .bind(asset_id)
        .bind(actor)
        .fetch_one(&mut *conn)
        .await
        .map_err(|_| DispatchFileError::Internal)?;
    if chat_ok {
        return Ok(true);
    }
    let project_rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT b.project_id FROM asset_bindings b \
         JOIN projects p ON p.tenant_id = b.tenant_id AND p.id = b.project_id \
         WHERE b.tenant_id = $1 AND b.asset_id = $2 AND b.scope_kind = 'project' \
           AND b.revoked_at IS NULL AND b.allowed_use = 'place' AND p.deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(asset_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(|_| DispatchFileError::Internal)?;
    for (project_id,) in project_rows {
        if project_viewable(conn, tenant_id, actor, project_id).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Authorizes one shared asset rendition for placement by `actor`, honoring an exact pinned
/// rendition when supplied. `catalog_icon` rows are bundled and need no tenant binding.
pub async fn authorize_asset_for_actor(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    asset_id: Uuid,
    pinned_rendition: Option<Uuid>,
) -> Result<AuthorizedMotionFile, MotionFileError> {
    let row: Option<(String, String, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
        "SELECT source_kind, status, revoked_at FROM assets \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id)
    .bind(asset_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| MotionFileError::Internal)?;
    let Some((source_kind, status, revoked_at)) = row else {
        return Err(MotionFileError::NotFound);
    };
    if revoked_at.is_some() || status != "ready" {
        return Err(MotionFileError::NotFound);
    }
    if source_kind != "catalog_icon"
        && !asset_placeable_for_actor(conn, tenant_id, actor, asset_id)
            .await
            .map_err(|_| MotionFileError::Internal)?
    {
        return Err(MotionFileError::NotFound);
    }
    type RenditionRow = (
        Uuid,
        String,
        String,
        i32,
        i32,
        i64,
        Option<chrono::DateTime<chrono::Utc>>,
        String,
    );
    let rendition: Option<RenditionRow> = if let Some(pinned) = pinned_rendition {
        sqlx::query_as(
            "SELECT id, sha256, mime, width, height, byte_size, revoked_at, object_key \
             FROM asset_renditions \
             WHERE tenant_id = $1 AND asset_id = $2 AND variant = 'canonical' AND id = $3",
        )
        .bind(tenant_id)
        .bind(asset_id)
        .bind(pinned)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|_| MotionFileError::Internal)?
    } else {
        sqlx::query_as(
            "SELECT id, sha256, mime, width, height, byte_size, revoked_at, object_key \
             FROM asset_renditions \
             WHERE tenant_id = $1 AND asset_id = $2 AND variant = 'canonical' \
               AND revoked_at IS NULL \
             ORDER BY normalization_revision DESC, id DESC LIMIT 1",
        )
        .bind(tenant_id)
        .bind(asset_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|_| MotionFileError::Internal)?
    };
    let Some((rendition_id, sha256, mime, width, height, byte_size, revoked_at, object_key)) =
        rendition
    else {
        return Err(MotionFileError::NotFound);
    };
    if revoked_at.is_some()
        || !mime.to_ascii_lowercase().starts_with("image/")
        || byte_size < 0
        || width <= 0
        || height <= 0
    {
        return Err(MotionFileError::NotFound);
    }
    let pixels = u64::from(u32::try_from(width).unwrap_or(0))
        .saturating_mul(u64::from(u32::try_from(height).unwrap_or(0)));
    if pixels > agents_motion::image_normalize::MAX_STILL_PIXELS {
        return Err(MotionFileError::NotFound);
    }
    Ok(AuthorizedMotionFile {
        file_id: asset_id,
        source_kind: "asset",
        stored_sha256: normalize_sha256(&sha256).or(Some(sha256)),
        mime,
        byte_size,
        object_key,
        asset_rendition_id: Some(rendition_id),
        width: u32::try_from(width).ok(),
        height: u32::try_from(height).ok(),
    })
}

pub(super) async fn authorize_asset_source_detail(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    file_id: Uuid,
    use_: MotionFileUse,
) -> Result<Option<AuthorizedMotionFile>, DispatchFileError> {
    if !asset_source_exists(conn, tenant_id, file_id).await? {
        return Ok(None);
    }
    if use_ != MotionFileUse::Image {
        return Err(DispatchFileError::Denied);
    }
    authorize_asset_for_actor(conn, tenant_id, actor, file_id, None)
        .await
        .map(Some)
        .map_err(|error| match error {
            MotionFileError::NotFound => DispatchFileError::NotFound,
            MotionFileError::Internal => DispatchFileError::Internal,
        })
}
