//! Resolves the persisted build identity for a Motion version export (F15).

use std::collections::BTreeMap;

use agents_kernel::{ApiError, ErrorCode};
use agents_motion::ENGINE_FINGERPRINT;
use agents_motion::schema::Scene;
use agents_prism::{
    motion_build_key, motion_design_revision, motion_media_manifest_sha256, scene_build_key,
};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::routes_workspace::common::internal;

fn media_not_ready() -> ApiError {
    ApiError::new(ErrorCode::Conflict)
        .message("This version's media is not ready yet. Try again shortly.")
}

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
    type ArtifactIdentity = (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
    );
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
    match artifact {
        Some((state, source_sha, font, media, saved_build, engine)) if state == "ready" => {
            let Some(saved_build) = saved_build else {
                return Err(media_not_ready());
            };
            let design = motion_design_revision(design_snapshot);
            let recomputed = motion_build_key(
                body.as_bytes(),
                &scene.assets,
                still_hashes,
                &font,
                &design,
                &engine,
            );
            if source_sha != manifest_sha256
                || font.is_empty()
                || media.as_deref() != Some(motion_media_manifest_sha256(still_hashes).as_str())
                || recomputed != saved_build
            {
                return Err(media_not_ready());
            }
            Ok((saved_build, engine))
        }
        _ => Ok((
            scene_build_key(scene, body.as_bytes(), still_hashes, design_snapshot),
            ENGINE_FINGERPRINT.to_owned(),
        )),
    }
}
