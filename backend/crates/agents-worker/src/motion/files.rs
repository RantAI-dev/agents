//! Actor-specific authorization and frozen grants for Motion scene assets (§7.5, §9).
//!
//! A tenant row alone never authorizes a file: chat attachments require the uploading actor,
//! a live non-incognito lifecycle and image/audio use; project files require live project view
//! access. Version grants freeze the authorizing actor and are revalidated before rendering and
//! delivery.

use std::collections::HashMap;

use agents_kernel::{ApiError, ErrorCode};
use agents_motion::schema::{Asset, Scene};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) use super::asset_source::authorize_asset_for_actor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionFileUse {
    Image,
    Audio,
}

impl MotionFileUse {
    const fn attachment_kind(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Audio => "audio",
        }
    }

    const fn mime_prefix(self) -> &'static str {
        match self {
            Self::Image => "image/",
            Self::Audio => "audio/",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MotionFileError {
    NotFound,
    Internal,
}

impl MotionFileError {
    pub fn into_api(self) -> ApiError {
        match self {
            Self::NotFound => ApiError::new(ErrorCode::InvalidRequest),
            Self::Internal => ApiError::new(ErrorCode::Internal),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DispatchFileError {
    NotFound,
    Expired,
    Denied,
    Mismatch,
    Internal,
}

impl DispatchFileError {
    fn as_motion(self) -> MotionFileError {
        match self {
            Self::Internal => MotionFileError::Internal,
            Self::NotFound | Self::Expired | Self::Denied | Self::Mismatch => {
                MotionFileError::NotFound
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct AuthorizedMotionFile {
    pub file_id: Uuid,
    pub source_kind: &'static str,
    /// `sha256:` or bare hex from the attachment row; project files store no digest.
    pub stored_sha256: Option<String>,
    pub mime: String,
    pub byte_size: i64,
    pub object_key: String,
    /// Exact shared-asset rendition when `source_kind == "asset"`.
    pub asset_rendition_id: Option<Uuid>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct FrozenMotionFile {
    pub asset_id: String,
    pub file_id: Uuid,
    pub source_kind: String,
    pub authorized_user_id: Uuid,
    pub sha256: String,
    pub mime: String,
    pub byte_size: i64,
    pub rendition_id: Option<Uuid>,
}

pub fn normalize_sha256(raw: &str) -> Option<String> {
    let value = raw.trim().strip_prefix("sha256:").unwrap_or(raw.trim());
    (value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

fn mime_matches_use(mime: &str, use_: MotionFileUse) -> bool {
    mime.trim()
        .to_ascii_lowercase()
        .starts_with(use_.mime_prefix())
}

#[derive(sqlx::FromRow)]
struct ChatFileRow {
    user_id: Uuid,
    kind: String,
    mime_type: String,
    object_key: String,
    byte_size: i64,
    sha256: String,
    is_incognito: bool,
    expired: bool,
}

async fn chat_attachment_for_actor_detail(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    file_id: Uuid,
    use_: MotionFileUse,
) -> Result<Option<AuthorizedMotionFile>, DispatchFileError> {
    let row: Option<ChatFileRow> = sqlx::query_as(
        "SELECT user_id, kind, mime_type, object_key, byte_size, sha256, is_incognito, \
                (expires_at IS NOT NULL AND expires_at <= now()) AS expired \
         FROM chat_attachments WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id)
    .bind(file_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| DispatchFileError::Internal)?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row.user_id != actor
        || row.is_incognito
        || row.kind != use_.attachment_kind()
        || !mime_matches_use(&row.mime_type, use_)
        || row.byte_size < 0
    {
        return Err(DispatchFileError::Denied);
    }
    if row.expired {
        return Err(DispatchFileError::Expired);
    }
    Ok(Some(AuthorizedMotionFile {
        file_id,
        source_kind: "chat_attachment",
        stored_sha256: normalize_sha256(&row.sha256).or(Some(row.sha256)),
        mime: row.mime_type,
        byte_size: row.byte_size,
        object_key: row.object_key,
        asset_rendition_id: None,
        width: None,
        height: None,
    }))
}

async fn chat_attachment_for_actor(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    file_id: Uuid,
    use_: MotionFileUse,
) -> Result<Option<AuthorizedMotionFile>, MotionFileError> {
    chat_attachment_for_actor_detail(conn, tenant_id, actor, file_id, use_)
        .await
        .map_err(DispatchFileError::as_motion)
}

/// Authorizes one chat attachment for the acting user and intended use.
pub async fn authorize_chat_attachment(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    file_id: Uuid,
    use_: MotionFileUse,
) -> Result<AuthorizedMotionFile, MotionFileError> {
    chat_attachment_for_actor(conn, tenant_id, actor, file_id, use_)
        .await?
        .ok_or(MotionFileError::NotFound)
}

#[derive(sqlx::FromRow)]
struct ProjectFileRow {
    project_id: Uuid,
    content_type: String,
    size_bytes: i64,
    object_key: String,
    source_kind: String,
    status: String,
}

async fn project_file_for_actor_detail(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    file_id: Uuid,
    use_: MotionFileUse,
) -> Result<Option<AuthorizedMotionFile>, DispatchFileError> {
    let row: Option<ProjectFileRow> = sqlx::query_as(
        "SELECT project_id, content_type, size_bytes, object_key, source_kind, status \
         FROM project_files WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id)
    .bind(file_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| DispatchFileError::Internal)?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row.source_kind != "file"
        || row.status != "ready"
        || row.size_bytes < 0
        || !mime_matches_use(&row.content_type, use_)
    {
        return Err(DispatchFileError::Denied);
    }
    if !project_viewable(conn, tenant_id, actor, row.project_id).await? {
        return Err(DispatchFileError::Denied);
    }
    Ok(Some(AuthorizedMotionFile {
        file_id,
        source_kind: "project_file",
        stored_sha256: None,
        mime: row.content_type,
        byte_size: row.size_bytes,
        object_key: row.object_key,
        asset_rendition_id: None,
        width: None,
        height: None,
    }))
}

pub(super) async fn project_viewable(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    project_id: Uuid,
) -> Result<bool, DispatchFileError> {
    let owner: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT owner_user_id FROM projects \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(project_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| DispatchFileError::Internal)?;
    let Some(owner) = owner else {
        return Ok(false);
    };
    if owner == Some(actor) {
        return Ok(true);
    }
    let member: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tenant_memberships \
         WHERE tenant_id = $1 AND user_id = $2 AND status = 'active')",
    )
    .bind(tenant_id)
    .bind(actor)
    .fetch_one(&mut *conn)
    .await
    .map_err(|_| DispatchFileError::Internal)?;
    if !member {
        return Ok(false);
    }
    let granted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resource_grants g \
         WHERE g.tenant_id = $1 AND g.resource_kind = 'project' AND g.resource_id = $2 \
           AND ((g.principal_kind = 'user' AND g.principal_id = $3) \
                OR (g.principal_kind = 'tenant' AND g.principal_id = g.tenant_id) \
                OR (g.principal_kind = 'org_unit' AND EXISTS ( \
                  SELECT 1 FROM org_unit_members m \
                  JOIN org_unit_closure c \
                    ON c.tenant_id = m.tenant_id AND c.descendant_id = m.org_unit_id \
                  WHERE m.tenant_id = $1 AND m.user_id = $3 AND c.ancestor_id = g.principal_id \
                ))))",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(actor)
    .fetch_one(&mut *conn)
    .await
    .map_err(|_| DispatchFileError::Internal)?;
    Ok(granted)
}

async fn authorize_file_for_actor_detail(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    file_id: Uuid,
    use_: MotionFileUse,
) -> Result<AuthorizedMotionFile, DispatchFileError> {
    if let Some(asset) =
        super::asset_source::authorize_asset_source_detail(conn, tenant_id, actor, file_id, use_)
            .await?
    {
        return Ok(asset);
    }
    if let Some(chat) =
        chat_attachment_for_actor_detail(conn, tenant_id, actor, file_id, use_).await?
    {
        return Ok(chat);
    }
    project_file_for_actor_detail(conn, tenant_id, actor, file_id, use_)
        .await?
        .ok_or(DispatchFileError::NotFound)
}

/// Authorizes a chat attachment or project file for the acting user and intended use.
pub async fn authorize_file_for_actor(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    file_id: Uuid,
    use_: MotionFileUse,
) -> Result<AuthorizedMotionFile, MotionFileError> {
    authorize_file_for_actor_detail(conn, tenant_id, actor, file_id, use_)
        .await
        .map_err(DispatchFileError::as_motion)
}

fn scene_asset_matches(asset: &Asset, file: &AuthorizedMotionFile) -> Result<(), MotionFileError> {
    let expected_hash = normalize_sha256(&asset.hash).ok_or(MotionFileError::NotFound)?;
    let expected_bytes = i64::try_from(asset.bytes).map_err(|_| MotionFileError::NotFound)?;
    if !asset.mime.eq_ignore_ascii_case(&file.mime) || expected_bytes != file.byte_size {
        return Err(MotionFileError::NotFound);
    }
    if let Some(width) = file.width
        && asset.width != width
    {
        return Err(MotionFileError::NotFound);
    }
    if let Some(height) = file.height
        && asset.height != height
    {
        return Err(MotionFileError::NotFound);
    }
    if matches!(file.source_kind, "chat_attachment" | "asset") {
        let stored = file
            .stored_sha256
            .as_deref()
            .and_then(normalize_sha256)
            .ok_or(MotionFileError::NotFound)?;
        if stored != expected_hash {
            return Err(MotionFileError::NotFound);
        }
    }
    Ok(())
}

/// Loads frozen per-version file grants.
pub async fn load_version_file_grants(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<HashMap<String, FrozenMotionFile>, MotionFileError> {
    type VersionFileGrantRow = (
        String,
        Uuid,
        String,
        Uuid,
        String,
        String,
        i64,
        Option<Uuid>,
    );
    let rows: Vec<VersionFileGrantRow> = sqlx::query_as(
        "SELECT asset_id, file_id, source_kind, authorized_user_id, sha256, mime, byte_size, \
                    rendition_id \
             FROM prism_motion_version_files \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(version)
    .fetch_all(&mut *conn)
    .await
    .map_err(|_| MotionFileError::Internal)?;
    Ok(rows
        .into_iter()
        .map(
            |(
                asset_id,
                file_id,
                source_kind,
                authorized_user_id,
                sha256,
                mime,
                byte_size,
                rendition_id,
            )| {
                (
                    asset_id.clone(),
                    FrozenMotionFile {
                        asset_id,
                        file_id,
                        source_kind,
                        authorized_user_id,
                        sha256,
                        mime,
                        byte_size,
                        rendition_id,
                    },
                )
            },
        )
        .collect())
}

/// Resolves and freezes every scene asset for one version before insertion. Existing frozen
/// grants (when editing an earlier cut) may carry an asset the actor cannot re-open directly,
/// but the authorized principal is revalidated live and the scene metadata must still match.
pub async fn resolve_scene_file_grants(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    scene: &Scene,
    carry_from: Option<(Uuid, i32)>,
) -> Result<Vec<FrozenMotionFile>, MotionFileError> {
    let existing = match carry_from {
        Some((prism_id, version)) => {
            load_version_file_grants(conn, tenant_id, prism_id, version).await?
        }
        None => HashMap::new(),
    };
    let mut grants = Vec::with_capacity(scene.assets.len());
    for asset in &scene.assets {
        let file_id =
            Uuid::parse_str(asset.file_id.trim()).map_err(|_| MotionFileError::NotFound)?;
        let expected_hash = normalize_sha256(&asset.hash).ok_or(MotionFileError::NotFound)?;
        let carried = existing
            .get(&asset.id)
            .filter(|grant| grant.file_id == file_id);
        if let Some(grant) = carried
            && grant.source_kind == "asset"
        {
            let file = authorize_asset_for_actor(
                conn,
                tenant_id,
                grant.authorized_user_id,
                file_id,
                grant.rendition_id,
            )
            .await?;
            scene_asset_matches(asset, &file)?;
            let stored = file
                .stored_sha256
                .as_deref()
                .and_then(normalize_sha256)
                .ok_or(MotionFileError::NotFound)?;
            if normalize_sha256(&grant.sha256).as_deref() != Some(stored.as_str())
                || !file.mime.eq_ignore_ascii_case(&grant.mime)
                || i64::try_from(asset.bytes).ok() != Some(grant.byte_size)
                || file.asset_rendition_id != grant.rendition_id
            {
                return Err(MotionFileError::NotFound);
            }
            grants.push(FrozenMotionFile {
                asset_id: asset.id.clone(),
                file_id,
                source_kind: "asset".to_owned(),
                authorized_user_id: grant.authorized_user_id,
                sha256: stored,
                mime: file.mime,
                byte_size: file.byte_size,
                rendition_id: file.asset_rendition_id,
            });
            continue;
        }
        let (resolved, authorized_user_id) =
            match authorize_file_for_actor(conn, tenant_id, actor, file_id, MotionFileUse::Image)
                .await
            {
                Ok(file) => {
                    scene_asset_matches(asset, &file)?;
                    (file, actor)
                }
                Err(MotionFileError::NotFound) => {
                    let carried = carried.ok_or(MotionFileError::NotFound)?;
                    if normalize_sha256(&carried.sha256).as_deref() != Some(expected_hash.as_str())
                    {
                        return Err(MotionFileError::NotFound);
                    }
                    let file = authorize_file_for_actor(
                        conn,
                        tenant_id,
                        carried.authorized_user_id,
                        file_id,
                        MotionFileUse::Image,
                    )
                    .await?;
                    scene_asset_matches(asset, &file)?;
                    if let Some(stored) = file.stored_sha256.as_deref().and_then(normalize_sha256)
                        && normalize_sha256(&carried.sha256).as_deref() != Some(stored.as_str())
                    {
                        return Err(MotionFileError::NotFound);
                    }
                    (file, carried.authorized_user_id)
                }
                Err(error) => return Err(error),
            };
        let sha256 = resolved
            .stored_sha256
            .as_deref()
            .and_then(normalize_sha256)
            .unwrap_or(expected_hash);
        grants.push(FrozenMotionFile {
            asset_id: asset.id.clone(),
            file_id: resolved.file_id,
            source_kind: resolved.source_kind.to_owned(),
            authorized_user_id,
            sha256,
            mime: asset.mime.clone(),
            byte_size: i64::try_from(asset.bytes).map_err(|_| MotionFileError::NotFound)?,
            rendition_id: resolved.asset_rendition_id,
        });
    }
    Ok(grants)
}

pub async fn store_version_file_grants(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
    grants: &[FrozenMotionFile],
) -> Result<(), MotionFileError> {
    for grant in grants {
        sqlx::query(
            "INSERT INTO prism_motion_version_files \
               (tenant_id, prism_id, version, asset_id, file_id, source_kind, \
                authorized_user_id, sha256, mime, byte_size, rendition_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
             ON CONFLICT (tenant_id, prism_id, version, asset_id) DO UPDATE SET \
               file_id = EXCLUDED.file_id, source_kind = EXCLUDED.source_kind, \
               authorized_user_id = EXCLUDED.authorized_user_id, sha256 = EXCLUDED.sha256, \
               mime = EXCLUDED.mime, byte_size = EXCLUDED.byte_size, \
               rendition_id = EXCLUDED.rendition_id",
        )
        .bind(tenant_id)
        .bind(prism_id)
        .bind(version)
        .bind(&grant.asset_id)
        .bind(grant.file_id)
        .bind(&grant.source_kind)
        .bind(grant.authorized_user_id)
        .bind(&grant.sha256)
        .bind(&grant.mime)
        .bind(grant.byte_size)
        .bind(grant.rendition_id)
        .execute(&mut *conn)
        .await
        .map_err(|_| MotionFileError::Internal)?;
    }
    pin_motion_version_assets(conn, tenant_id, prism_id, version, grants).await
}

async fn revalidate_version_files_detail(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
    scene: &Scene,
) -> Result<HashMap<String, AuthorizedMotionFile>, DispatchFileError> {
    let grants = load_version_file_grants(conn, tenant_id, prism_id, version)
        .await
        .map_err(|error| match error {
            MotionFileError::NotFound => DispatchFileError::NotFound,
            MotionFileError::Internal => DispatchFileError::Internal,
        })?;
    let mut out = HashMap::new();
    for asset in &scene.assets {
        let file_id =
            Uuid::parse_str(asset.file_id.trim()).map_err(|_| DispatchFileError::NotFound)?;
        let grant = grants.get(&asset.id).ok_or(DispatchFileError::NotFound)?;
        if grant.file_id != file_id {
            return Err(DispatchFileError::NotFound);
        }
        let expected_hash = normalize_sha256(&asset.hash).ok_or(DispatchFileError::NotFound)?;
        let grant_hash = normalize_sha256(&grant.sha256).ok_or(DispatchFileError::NotFound)?;
        if grant_hash != expected_hash
            || !asset.mime.eq_ignore_ascii_case(&grant.mime)
            || i64::try_from(asset.bytes).ok() != Some(grant.byte_size)
        {
            return Err(DispatchFileError::NotFound);
        }
        if grant.source_kind == "asset" {
            let file = authorize_asset_for_actor(
                conn,
                tenant_id,
                grant.authorized_user_id,
                file_id,
                grant.rendition_id,
            )
            .await
            .map_err(|error| match error {
                MotionFileError::NotFound => DispatchFileError::NotFound,
                MotionFileError::Internal => DispatchFileError::Internal,
            })?;
            let stored = file
                .stored_sha256
                .as_deref()
                .and_then(normalize_sha256)
                .ok_or(DispatchFileError::NotFound)?;
            if stored != grant_hash
                || !file.mime.eq_ignore_ascii_case(&grant.mime)
                || file.byte_size != grant.byte_size
                || file.asset_rendition_id != grant.rendition_id
            {
                return Err(DispatchFileError::NotFound);
            }
            scene_asset_matches(asset, &file).map_err(|_| DispatchFileError::Mismatch)?;
            out.insert(asset.id.clone(), file);
            continue;
        }
        let file = authorize_file_for_actor_detail(
            conn,
            tenant_id,
            grant.authorized_user_id,
            file_id,
            MotionFileUse::Image,
        )
        .await?;
        if file.source_kind != grant.source_kind {
            return Err(DispatchFileError::Denied);
        }
        scene_asset_matches(asset, &file).map_err(|_| DispatchFileError::Mismatch)?;
        out.insert(asset.id.clone(), file);
    }
    Ok(out)
}

/// Revalidates every scene asset of a version against its frozen grant and live file rights.
pub async fn revalidate_version_files(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
    scene: &Scene,
) -> Result<HashMap<String, AuthorizedMotionFile>, MotionFileError> {
    revalidate_version_files_detail(conn, tenant_id, prism_id, version, scene)
        .await
        .map_err(DispatchFileError::as_motion)
}

/// Revalidates candidate assets of a proposal: unchanged base assets reuse the base version's
/// frozen grant, while replacement assets are authorized for the proposal owner.
pub async fn revalidate_proposal_files(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    proposal_id: Uuid,
    scene: &Scene,
) -> Result<HashMap<String, AuthorizedMotionFile>, MotionFileError> {
    let proposal: Option<(i32, Uuid)> = sqlx::query_as(
        "SELECT base_version, owner_user_id FROM prism_motion_proposals \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(proposal_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| MotionFileError::Internal)?;
    let Some((base_version, owner)) = proposal else {
        return Err(MotionFileError::NotFound);
    };
    let base_grants = load_version_file_grants(conn, tenant_id, prism_id, base_version).await?;
    let mut out = HashMap::new();
    for asset in &scene.assets {
        let file_id =
            Uuid::parse_str(asset.file_id.trim()).map_err(|_| MotionFileError::NotFound)?;
        let base = base_grants
            .get(&asset.id)
            .filter(|grant| grant.file_id == file_id);
        let actor = base.map_or(owner, |grant| grant.authorized_user_id);
        let file = if let Some(grant) = base
            && grant.source_kind == "asset"
        {
            authorize_asset_for_actor(conn, tenant_id, actor, file_id, grant.rendition_id).await?
        } else {
            authorize_file_for_actor(conn, tenant_id, actor, file_id, MotionFileUse::Image).await?
        };
        scene_asset_matches(asset, &file)?;
        out.insert(asset.id.clone(), file);
    }
    Ok(out)
}

/// Pins the exact shared-asset renditions used by one saved Motion version.
pub async fn pin_motion_version_assets(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
    grants: &[FrozenMotionFile],
) -> Result<(), MotionFileError> {
    if !grants.iter().any(|grant| grant.source_kind == "asset") {
        return Ok(());
    }
    sqlx::query(
        "DELETE FROM prism_version_assets \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(version)
    .execute(&mut *conn)
    .await
    .map_err(|_| MotionFileError::Internal)?;
    let mut pin_index = 0usize;
    for grant in grants {
        if grant.source_kind != "asset" {
            continue;
        }
        let Some(rendition_id) = grant.rendition_id else {
            return Err(MotionFileError::NotFound);
        };
        type Row = (String, String, i32, i32, i64);
        let row: Option<Row> = sqlx::query_as(
            "SELECT sha256, mime, width, height, byte_size FROM asset_renditions \
             WHERE tenant_id = $1 AND id = $2 AND asset_id = $3 AND revoked_at IS NULL",
        )
        .bind(tenant_id)
        .bind(rendition_id)
        .bind(grant.file_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|_| MotionFileError::Internal)?;
        let Some((sha256, mime, width, height, byte_size)) = row else {
            return Err(MotionFileError::NotFound);
        };
        pin_index = pin_index.saturating_add(1);
        let handle = format!("asset:a{pin_index}");
        sqlx::query(
            "INSERT INTO prism_version_assets \
               (id, tenant_id, prism_id, version, handle, asset_id, rendition_id, \
                built_in_revision, digest, mime, width, height, byte_size, allowed_use, \
                placement, authorizing_user_id, provenance) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, $8, $9, $10, $11, $12, 'place', \
                     '{}'::jsonb, $13, $14) \
             ON CONFLICT (tenant_id, prism_id, version, handle) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(prism_id)
        .bind(version)
        .bind(&handle)
        .bind(grant.file_id)
        .bind(rendition_id)
        .bind(&sha256)
        .bind(&mime)
        .bind(width)
        .bind(height)
        .bind(byte_size)
        .bind(grant.authorized_user_id)
        .bind(serde_json::json!({
            "source": "motion",
            "sceneAssetId": grant.asset_id,
        }))
        .execute(&mut *conn)
        .await
        .map_err(|_| MotionFileError::Internal)?;
    }
    Ok(())
}

/// Checks an explicit asset replacement operation and returns the operation with asset metadata
/// derived server-side. Legacy file references keep their strict client-hash check.
pub async fn normalize_replacement_asset_op(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    op: &Value,
) -> Result<Value, MotionFileError> {
    let Some(file_id_text) = op.get("fileId").and_then(Value::as_str) else {
        return Err(MotionFileError::NotFound);
    };
    let file_id = Uuid::parse_str(file_id_text).map_err(|_| MotionFileError::NotFound)?;
    let is_asset = super::asset_source::asset_source_exists(conn, tenant_id, file_id)
        .await
        .map_err(|_| MotionFileError::Internal)?;
    if !is_asset {
        let _ = authorize_replacement_asset(conn, tenant_id, actor, op).await?;
        return Ok(op.clone());
    }
    let file = authorize_asset_for_actor(conn, tenant_id, actor, file_id, None).await?;
    let hash = file
        .stored_sha256
        .as_deref()
        .and_then(normalize_sha256)
        .ok_or(MotionFileError::NotFound)?;
    let mut normalized = op.as_object().cloned().ok_or(MotionFileError::NotFound)?;
    normalized.insert("hash".to_owned(), Value::String(format!("sha256:{hash}")));
    normalized.insert("mime".to_owned(), Value::String(file.mime));
    normalized.insert("bytes".to_owned(), Value::from(file.byte_size));
    if let Some(width) = file.width {
        normalized.insert("width".to_owned(), Value::from(width));
    }
    if let Some(height) = file.height {
        normalized.insert("height".to_owned(), Value::from(height));
    }
    Ok(Value::Object(normalized))
}

/// Checks an explicit asset replacement operation for the acting user and content identity.
pub async fn authorize_replacement_asset(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    op: &Value,
) -> Result<AuthorizedMotionFile, MotionFileError> {
    let Some(file_id_text) = op.get("fileId").and_then(Value::as_str) else {
        return Err(MotionFileError::NotFound);
    };
    let file_id = Uuid::parse_str(file_id_text).map_err(|_| MotionFileError::NotFound)?;
    let file =
        authorize_file_for_actor(conn, tenant_id, actor, file_id, MotionFileUse::Image).await?;
    let mime = op
        .get("mime")
        .and_then(Value::as_str)
        .ok_or(MotionFileError::NotFound)?;
    let bytes = op
        .get("bytes")
        .and_then(Value::as_u64)
        .and_then(|value| i64::try_from(value).ok())
        .ok_or(MotionFileError::NotFound)?;
    let hash = op
        .get("hash")
        .and_then(Value::as_str)
        .and_then(normalize_sha256)
        .ok_or(MotionFileError::NotFound)?;
    let width = op
        .get("width")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or(MotionFileError::NotFound);
    let height = op
        .get("height")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or(MotionFileError::NotFound);
    let width = width?;
    let height = height?;
    if !mime.eq_ignore_ascii_case(&file.mime) || bytes != file.byte_size {
        return Err(MotionFileError::NotFound);
    }
    if let Some(actual_width) = file.width
        && width != actual_width
    {
        return Err(MotionFileError::NotFound);
    }
    if let Some(actual_height) = file.height
        && height != actual_height
    {
        return Err(MotionFileError::NotFound);
    }
    if let Some(stored) = file.stored_sha256.as_deref().and_then(normalize_sha256)
        && stored != hash
    {
        return Err(MotionFileError::NotFound);
    }
    Ok(file)
}

/// Rechecks frozen version grants and live file authorization before a proposal model dispatch.
/// Expired, revoked or changed live files are drift; a vanished frozen file row is unavailable.
pub(crate) async fn revalidate_dispatch_version_files(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
    scene: &Scene,
) -> Result<(), DispatchFileError> {
    revalidate_version_files_detail(conn, tenant_id, prism_id, version, scene)
        .await
        .map(|_| ())
}
