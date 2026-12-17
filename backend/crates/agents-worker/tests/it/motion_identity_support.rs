//! Shared worker identity-test fixture helpers: keep seeded ready rows verifiably identified.

use std::collections::BTreeMap;

use agents_db::{DbPool, TenantTx};
use agents_kernel::TenantId;
use agents_worker::motion::persist_motion_version_identity;

type BoxResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Sets a seeded artifact's saved engine and, for a ready row, its matching verified identity.
pub(crate) async fn set_engine(
    pool: &DbPool,
    tenant: TenantId,
    prism_id: uuid::Uuid,
    version: i32,
    fingerprint: &str,
) -> BoxResult<()> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let version_row: Option<(String, Option<serde_json::Value>)> = sqlx::query_as(
        "SELECT body_content, design_snapshot_json FROM prism_versions \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(version)
    .fetch_optional(tx.conn())
    .await?;
    let still_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT asset_id, sha256 FROM prism_motion_stills \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(version)
    .fetch_all(tx.conn())
    .await?;
    if let Some((body, snapshot)) = version_row {
        let stills: BTreeMap<String, String> = still_rows.into_iter().collect();
        let assets = agents_motion::validate_scene(
            body.as_bytes(),
            agents_motion::ValidateOptions { max_schema: 2 },
        )
        .map(|scene| scene.assets)
        .unwrap_or_default();
        let font = agents_motion::font_manifest_hash();
        let design = agents_prism::motion_design_revision(snapshot.as_ref());
        let build_key = agents_prism::motion_build_key(
            body.as_bytes(),
            &assets,
            &stills,
            &font,
            &design,
            fingerprint,
        );
        let media = agents_prism::motion_media_manifest_sha256(&stills);
        sqlx::query(
            "UPDATE prism_motion_artifacts \
             SET engine_fingerprint = $4, font_manifest_hash = $5, \
                 normalized_media_sha256 = $6, design_revision = $7, \
                 build_key = CASE WHEN state = 'ready' THEN $8 ELSE build_key END \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .bind(fingerprint)
        .bind(&font)
        .bind(&media)
        .bind(&design)
        .bind(&build_key)
        .execute(tx.conn())
        .await?;
    } else {
        sqlx::query(
            "UPDATE prism_motion_artifacts SET engine_fingerprint = $4 \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .bind(fingerprint)
        .execute(tx.conn())
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Inserts one saved Motion version and persists its immutable saved-build identity in the same
/// transaction, as every production version writer does.
pub(crate) async fn insert_version(
    tx: &mut TenantTx<'_>,
    tenant: TenantId,
    prism_id: uuid::Uuid,
    version: i32,
    body_text: &str,
    content_sha: &str,
) -> BoxResult<()> {
    let manifest_key =
        format!("tenants/{tenant}/prisms/{prism_id}/versions/{version}/manifest.json");
    let lineage_json = if version > 1 {
        let previous: Option<String> = sqlx::query_scalar(
            "SELECT body_content FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(tenant.as_uuid())
        .bind(prism_id)
        .bind(version - 1)
        .fetch_optional(tx.conn())
        .await?;
        previous.and_then(|previous_body| {
            agents_prism::derive_lineage_json(version - 1, version, &previous_body, body_text, &[])
        })
    } else {
        None
    };
    sqlx::query(
        "INSERT INTO prism_versions \
           (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, \
            design_snapshot_json, entry_file, language, saved_by_person, validation_status, origin, \
            lineage_json) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, 'motion.json', 'json', true, 'pending', 'person', $8)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(version)
    .bind(manifest_key)
    .bind(content_sha)
    .bind(body_text)
    .bind(&lineage_json)
    .execute(tx.conn())
    .await?;
    persist_motion_version_identity(
        tx.conn(),
        tenant.as_uuid(),
        prism_id,
        version,
        content_sha,
        None,
    )
    .await?;
    Ok(())
}
