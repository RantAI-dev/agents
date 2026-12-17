//! Immutable saved-build identity for Motion versions (re-audit N09).
//!
//! The trusted identity is persisted with the version row before any asynchronous work and is
//! never replaced with the running engine. Ready rows are verified against their immutable source,
//! normalized stills, packed fonts, design revision and saved engine; legacy metadata is recovered
//! only when the saved build key still verifies.

use std::collections::BTreeMap;

use agents_motion::ValidateOptions;
use agents_prism::{
    motion_build_key, motion_design_revision, motion_media_manifest_sha256, validate_scene,
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

pub const IDENTITY_UNAVAILABLE_CODE: &str = "identity_unavailable";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MotionVersionIdentity {
    pub version: i32,
    pub state: String,
    pub engine_fingerprint: Option<String>,
    pub font_manifest_hash: Option<String>,
    pub source_sha256: String,
    pub media_manifest_sha256: Option<String>,
    pub design_revision: String,
    pub build_key: Option<String>,
    pub poster_sha256: Option<String>,
    pub proof_available: bool,
    pub legacy_recovered: bool,
    pub error_code: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct ArtifactIdentityRow {
    pub(crate) state: String,
    pub(crate) source_sha256: String,
    pub(crate) engine_fingerprint: String,
    pub(crate) font_manifest_hash: String,
    pub(crate) normalized_media_sha256: Option<String>,
    pub(crate) design_revision: String,
    pub(crate) build_key: Option<String>,
    pub(crate) poster_sha256: Option<String>,
    pub(crate) error_code: Option<String>,
    pub(crate) attempts: i32,
    pub(crate) claimed_at: Option<DateTime<Utc>>,
    pub(crate) updated_at: DateTime<Utc>,
}

#[must_use]
pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn nonempty_hex(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|value| is_sha256_hex(value))
        .map(ToOwned::to_owned)
}

/// Persists the trusted saved-build identity in the version-creation transaction, before any
/// asynchronous render or media work starts. An existing identity row is immutable.
///
/// # Errors
/// Returns a database error when the artifact row cannot be inserted.
pub async fn persist_motion_version_identity(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
    source_sha256: &str,
    design_snapshot: Option<&Value>,
) -> Result<(), sqlx::Error> {
    let font_manifest = agents_motion::font_manifest_hash();
    let design_revision = motion_design_revision(design_snapshot);
    sqlx::query(
        "INSERT INTO prism_motion_artifacts \
           (tenant_id, prism_id, version, state, source_sha256, engine_fingerprint, \
            font_manifest_hash, design_revision, attempts, created_at, updated_at) \
         VALUES ($1, $2, $3, 'pending', $4, $5, $6, $7, 0, now(), now()) \
         ON CONFLICT (tenant_id, prism_id, version) DO NOTHING",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(version)
    .bind(source_sha256)
    .bind(agents_motion::ENGINE_FINGERPRINT)
    .bind(&font_manifest)
    .bind(&design_revision)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub(crate) async fn load_still_hashes(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<BTreeMap<String, String>, sqlx::Error> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT asset_id, sha256 FROM prism_motion_stills \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 ORDER BY asset_id ASC",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(version)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.into_iter().collect())
}

struct VerifiedReady {
    engine: String,
    font: String,
    media: String,
    design: String,
    build_key: String,
    legacy_recovered: bool,
}

fn verify_ready_row(
    row: &ArtifactIdentityRow,
    body: &str,
    content_sha: &str,
    scene: Option<&agents_motion::schema::Scene>,
    still_hashes: &BTreeMap<String, String>,
    design_revision: &str,
    media_manifest: &str,
) -> Option<VerifiedReady> {
    if row.state != "ready" || row.source_sha256 != content_sha || !is_sha256_hex(content_sha) {
        return None;
    }
    let scene = scene?;
    if still_hashes.len() != scene.assets.len()
        || scene
            .assets
            .iter()
            .any(|asset| !still_hashes.contains_key(&asset.id))
    {
        return None;
    }
    let engine = row.engine_fingerprint.trim();
    if engine.is_empty() || !engine.starts_with("motion-engine/") {
        return None;
    }
    let mut legacy_recovered = false;
    let current_font = agents_motion::font_manifest_hash();
    let font = match row.font_manifest_hash.trim() {
        "" => {
            legacy_recovered = true;
            current_font.clone()
        }
        value if is_sha256_hex(value) => value.to_owned(),
        _ => return None,
    };
    if engine == agents_motion::ENGINE_FINGERPRINT && font != current_font {
        return None;
    }
    let media = match row.normalized_media_sha256.as_deref().map(str::trim) {
        None | Some("") => {
            legacy_recovered = true;
            media_manifest.to_owned()
        }
        Some(value) if is_sha256_hex(value) && value == media_manifest => value.to_owned(),
        _ => return None,
    };
    let design = match row.design_revision.trim() {
        "" => {
            legacy_recovered = true;
            design_revision.to_owned()
        }
        value if value == design_revision => value.to_owned(),
        _ => return None,
    };
    let saved_build = nonempty_hex(row.build_key.as_deref())?;
    let recomputed = motion_build_key(
        body.as_bytes(),
        &scene.assets,
        still_hashes,
        &font,
        &design,
        engine,
    );
    if recomputed != saved_build {
        return None;
    }
    Some(VerifiedReady {
        engine: engine.to_owned(),
        font,
        media,
        design,
        build_key: saved_build,
        legacy_recovered,
    })
}

fn unavailable_identity(
    version: i32,
    source_sha256: String,
    design_revision: String,
    row: Option<&ArtifactIdentityRow>,
    poster_sha256: Option<String>,
    error_code: &str,
) -> MotionVersionIdentity {
    let engine = row
        .map(|value| value.engine_fingerprint.trim())
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let font = row.and_then(|value| nonempty_hex(Some(&value.font_manifest_hash)));
    let media = row.and_then(|value| nonempty_hex(value.normalized_media_sha256.as_deref()));
    let design = row
        .map(|value| value.design_revision.trim())
        .filter(|value| !value.is_empty())
        .map_or(design_revision, ToOwned::to_owned);
    let stored_error = row.and_then(|value| value.error_code.clone());
    MotionVersionIdentity {
        version,
        state: "unavailable".to_owned(),
        engine_fingerprint: engine,
        font_manifest_hash: font,
        source_sha256,
        media_manifest_sha256: media,
        design_revision: design,
        build_key: None,
        proof_available: poster_sha256.is_some(),
        poster_sha256,
        legacy_recovered: false,
        error_code: Some(stored_error.unwrap_or_else(|| error_code.to_owned())),
    }
}

async fn persist_recovered_metadata(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
    row: &ArtifactIdentityRow,
    verified: &VerifiedReady,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE prism_motion_artifacts \
         SET font_manifest_hash = CASE WHEN font_manifest_hash = '' THEN $5 \
                                       ELSE font_manifest_hash END, \
             normalized_media_sha256 = COALESCE(normalized_media_sha256, $6), \
             design_revision = CASE WHEN design_revision = '' THEN $7 ELSE design_revision END, \
             approved_at = COALESCE(approved_at, updated_at) \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 AND state = 'ready' \
           AND source_sha256 = $4 AND build_key = $8",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(version)
    .bind(&row.source_sha256)
    .bind(&verified.font)
    .bind(&verified.media)
    .bind(&verified.design)
    .bind(&verified.build_key)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Resolves the trustworthy, version-specific saved identity for a Motion version. Never falls back
/// to the running engine or packaged fonts for a known saved build. With `persist_recovery`, a
/// legacy ready row's missing metadata is written back only after its saved build key verifies.
///
/// # Errors
/// Returns a database error when reading the version, artifact or stills fails.
pub async fn resolve_motion_version_identity(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
    persist_recovery: bool,
) -> Result<Option<MotionVersionIdentity>, sqlx::Error> {
    let version_row: Option<(String, String, String, Option<Value>)> = sqlx::query_as(
        "SELECT p.kind, v.body_content, v.content_sha256, v.design_snapshot_json \
         FROM prisms p \
         JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
           AND v.version = $3 \
         WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((kind, body, content_sha, design_snapshot)) = version_row else {
        return Ok(None);
    };
    if kind != "motion" {
        return Ok(None);
    }
    let design_revision = motion_design_revision(design_snapshot.as_ref());
    let artifact: Option<ArtifactIdentityRow> = sqlx::query_as(
        "SELECT state, source_sha256, engine_fingerprint, font_manifest_hash, \
                normalized_media_sha256, design_revision, build_key, poster_sha256, error_code, \
                attempts, claimed_at, updated_at \
         FROM prism_motion_artifacts \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(&mut *conn)
    .await?;
    let still_hashes = load_still_hashes(conn, tenant_id, prism_id, version).await?;
    let media_manifest = motion_media_manifest_sha256(&still_hashes);
    let Some(row) = artifact else {
        return Ok(Some(unavailable_identity(
            version,
            content_sha,
            design_revision,
            None,
            None,
            IDENTITY_UNAVAILABLE_CODE,
        )));
    };
    let poster = nonempty_hex(row.poster_sha256.as_deref());
    if row.state == "ready" {
        let scene = validate_scene(body.as_bytes(), ValidateOptions { max_schema: 2 }).ok();
        let Some(verified) = verify_ready_row(
            &row,
            &body,
            &content_sha,
            scene.as_ref(),
            &still_hashes,
            &design_revision,
            &media_manifest,
        ) else {
            return Ok(Some(unavailable_identity(
                version,
                content_sha,
                design_revision,
                Some(&row),
                poster,
                IDENTITY_UNAVAILABLE_CODE,
            )));
        };
        if persist_recovery && verified.legacy_recovered {
            persist_recovered_metadata(conn, tenant_id, prism_id, version, &row, &verified).await?;
        }
        return Ok(Some(MotionVersionIdentity {
            version,
            state: "ready".to_owned(),
            engine_fingerprint: Some(verified.engine),
            font_manifest_hash: Some(verified.font),
            source_sha256: content_sha,
            media_manifest_sha256: Some(verified.media),
            design_revision: verified.design,
            build_key: Some(verified.build_key),
            poster_sha256: poster,
            proof_available: row.poster_sha256.is_some(),
            legacy_recovered: verified.legacy_recovered,
            error_code: None,
        }));
    }

    // A non-ready row is an explicit unavailable cut for playback, geometry and export. It keeps
    // its saved engine/fonts/source/design and any last proof, never the running build.
    let engine = Some(row.engine_fingerprint.trim())
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let font = nonempty_hex(Some(&row.font_manifest_hash));
    let media = nonempty_hex(row.normalized_media_sha256.as_deref())
        .or_else(|| (!still_hashes.is_empty()).then_some(media_manifest.clone()));
    let design = if row.design_revision.trim().is_empty() {
        design_revision.clone()
    } else {
        row.design_revision.trim().to_owned()
    };
    let state = if row.state.trim().is_empty() {
        "unavailable".to_owned()
    } else {
        row.state.clone()
    };
    Ok(Some(MotionVersionIdentity {
        version,
        state,
        engine_fingerprint: engine,
        font_manifest_hash: font,
        source_sha256: if row.source_sha256.trim().is_empty() {
            content_sha
        } else {
            row.source_sha256.clone()
        },
        media_manifest_sha256: media,
        design_revision: if design.is_empty() {
            design_revision
        } else {
            design
        },
        build_key: None,
        poster_sha256: poster,
        proof_available: row.poster_sha256.is_some(),
        legacy_recovered: false,
        error_code: row.error_code,
    }))
}

/// The verification inputs for a ready artifact row, exposed for the worker claim path.
pub(crate) struct ReadyCheck {
    pub(crate) font: String,
    pub(crate) design: String,
    pub(crate) legacy_recovered: bool,
}

/// Verifies a ready artifact row before it may be replayed or before legacy recovery is written.
pub(crate) fn check_ready_artifact(
    row: &ArtifactIdentityRow,
    body: &str,
    content_sha: &str,
    scene: Option<&agents_motion::schema::Scene>,
    still_hashes: &BTreeMap<String, String>,
    design_revision: &str,
    media_manifest: &str,
) -> Option<ReadyCheck> {
    let verified = verify_ready_row(
        row,
        body,
        content_sha,
        scene,
        still_hashes,
        design_revision,
        media_manifest,
    )?;
    let _ = verified.engine;
    Some(ReadyCheck {
        font: verified.font,
        design: verified.design,
        legacy_recovered: verified.legacy_recovered,
    })
}

/// Loads the artifact row locked for the claim path.
pub(crate) async fn load_artifact_for_claim(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<Option<ArtifactIdentityRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT state, source_sha256, engine_fingerprint, font_manifest_hash, \
                normalized_media_sha256, design_revision, build_key, poster_sha256, error_code, \
                attempts, claimed_at, updated_at \
         FROM prism_motion_artifacts \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(&mut *conn)
    .await
}
