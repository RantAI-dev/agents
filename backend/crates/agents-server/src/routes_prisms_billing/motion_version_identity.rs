//! Server-side helpers for the trusted saved-build identity of Motion versions (re-audit N09).

use std::collections::BTreeMap;

use agents_kernel::{ApiError, format_iso_utc};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use super::dto::{MotionVersionIdentityDto, PrismVersionDto};
use crate::routes_workspace::common::internal;

/// Persists the immutable saved-build identity in the version write transaction.
pub(crate) async fn persist_version_identity(
    conn: &mut PgConnection,
    is_motion: bool,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
    source_sha256: &str,
    design_snapshot: Option<&Value>,
) -> Result<(), ApiError> {
    if !is_motion {
        return Ok(());
    }
    agents_worker::motion::persist_motion_version_identity(
        conn,
        tenant,
        prism_id,
        version,
        source_sha256,
        design_snapshot,
    )
    .await
    .map_err(|_| internal())
}

/// Resolves the trustworthy version-specific identity for API responses.
pub(crate) async fn version_identity(
    conn: &mut PgConnection,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<Option<MotionVersionIdentityDto>, ApiError> {
    agents_worker::motion::resolve_motion_version_identity(conn, tenant, prism_id, version, true)
        .await
        .map(|identity| identity.map(MotionVersionIdentityDto::from))
        .map_err(|_| internal())
}

pub(crate) type VersionListRow = (
    Uuid,
    i32,
    String,
    String,
    DateTime<Utc>,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<DateTime<Utc>>,
    Option<String>,
    Option<Value>,
    Option<String>,
    Option<Value>,
);

#[allow(
    clippy::too_many_arguments,
    reason = "maps one stored version row to its DTO"
)]
pub(crate) async fn version_dto(
    conn: &mut PgConnection,
    tenant: Uuid,
    prism_id: Uuid,
    is_motion: bool,
    row: VersionListRow,
) -> Result<PrismVersionDto, ApiError> {
    let (
        id,
        version,
        manifest_object_key,
        content_sha256,
        at,
        body_content,
        entry_file,
        language,
        validation_status,
        validation_diagnostics,
        validation_checked_at,
        repair_status,
        design_snapshot,
        model,
        lineage,
    ) = row;
    let motion_identity = if is_motion {
        version_identity(conn, tenant, prism_id, version).await?
    } else {
        None
    };
    Ok(PrismVersionDto {
        id,
        version,
        manifest_object_key,
        content_sha256,
        body_content,
        created_at: format_iso_utc(at),
        entry_file,
        language,
        validation_status: super::prism_validate::effective_status(
            validation_status.as_deref(),
            validation_checked_at,
            Utc::now(),
        )
        .to_owned(),
        validation_diagnostics: super::prism_validate::parse_diagnostics(
            validation_diagnostics.as_deref(),
        ),
        repair_status,
        resolved_theme: agents_sandbox::ResolvedDesignPalette::from_snapshot(
            design_snapshot.as_ref(),
        )
        .to_var_map(),
        model,
        lineage,
        motion_identity,
    })
}

/// Builds the accepted-proposal version response with its resolved saved-build identity.
#[allow(
    clippy::too_many_arguments,
    reason = "all fields come from the accepted version row and its validated manifest"
)]
pub(crate) async fn accepted_version_dto(
    conn: &mut PgConnection,
    tenant: Uuid,
    prism_id: Uuid,
    version_id: Uuid,
    version: i32,
    manifest_object_key: String,
    content_sha256: String,
    body_content: String,
    created: DateTime<Utc>,
    entry_file: String,
    resolved_theme: BTreeMap<String, String>,
    model: Option<String>,
    lineage: Option<Value>,
) -> Result<PrismVersionDto, ApiError> {
    let motion_identity = version_identity(conn, tenant, prism_id, version).await?;
    Ok(PrismVersionDto {
        id: version_id,
        version,
        manifest_object_key,
        content_sha256,
        body_content,
        created_at: format_iso_utc(created),
        entry_file: Some(entry_file),
        language: None,
        validation_status: "ok".to_owned(),
        validation_diagnostics: Vec::new(),
        repair_status: None,
        resolved_theme,
        model,
        lineage,
        motion_identity,
    })
}
