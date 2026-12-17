//! Resolves the persisted build identity for a Motion version export (F15, re-audit N09).

use std::collections::BTreeMap;

use agents_kernel::{ApiError, ErrorCode};
use agents_motion::schema::Scene;
use agents_worker::motion::{ExportArtifactRow, resolve_saved_export_identity};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::routes_workspace::common::internal;

fn media_not_ready() -> ApiError {
    ApiError::new(ErrorCode::Conflict)
        .message("This version's media is not ready yet. Try again shortly.")
}

type ArtifactIdentity = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
);

/// Reads the saved artifact row and verifies the export build identity. A non-ready or
/// inconsistent saved build is refused rather than replaced with the running engine; only a fresh
/// source-only version with no artifact row uses the current engine identity.
///
/// # Errors
/// Returns a typed conflict when the version's saved build or media is unavailable.
#[allow(
    clippy::too_many_arguments,
    reason = "export identity needs the version inputs and stored artifact identity"
)]
pub(super) async fn resolve_export_identity(
    conn: &mut PgConnection,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
    body: &str,
    scene: &Scene,
    still_hashes: &BTreeMap<String, String>,
    design_snapshot: Option<&Value>,
    manifest_sha256: &str,
) -> Result<(String, String), ApiError> {
    let artifact: Option<ArtifactIdentity> = sqlx::query_as(
        "SELECT state, source_sha256, font_manifest_hash, normalized_media_sha256, \
                build_key, engine_fingerprint \
         FROM prism_motion_artifacts \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(conn)
    .await
    .map_err(|_| internal())?;
    let mapped = artifact
        .as_ref()
        .map(
            |(state, source_sha, font, media, build, engine)| ExportArtifactRow {
                state: state.clone(),
                source_sha256: source_sha.clone(),
                font_manifest_hash: font.clone(),
                normalized_media_sha256: media.clone(),
                build_key: build.clone(),
                engine_fingerprint: engine.clone(),
            },
        );
    let resolved = resolve_saved_export_identity(
        mapped.as_ref(),
        manifest_sha256,
        body,
        scene,
        still_hashes,
        design_snapshot,
    )
    .map_err(|_| media_not_ready())?;
    Ok((resolved.build_key, resolved.engine_fingerprint))
}
