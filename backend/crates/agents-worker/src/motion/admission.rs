//! One admission path for every Motion Prism write: capability switch, locked expected base and
//! schema ceiling (`MOTION_MAX_SCHEMA`) before a version can be inserted, plus frozen file grants.

use agents_kernel::{ApiError, ErrorCode};
use agents_motion::schema::Scene;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use super::files::{
    FrozenMotionFile, MotionFileError, MotionFileUse, authorize_file_for_actor,
    resolve_scene_file_grants,
};
use super::{MotionCapability, MotionSwitches, motion_max_schema};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionWriteTarget {
    NewPrism,
    ExistingPrism {
        prism_id: Uuid,
        expected_base_version: Option<i32>,
    },
}

pub struct MotionWriteRequest<'a> {
    pub tenant_id: Uuid,
    pub actor_user_id: Uuid,
    pub capability: MotionCapability,
    pub target: MotionWriteTarget,
    pub body: &'a str,
    /// Earlier immutable version whose frozen file grants may carry unchanged assets.
    pub carry_from: Option<(Uuid, i32)>,
}

#[derive(Debug, Clone)]
pub struct AdmittedMotionWrite {
    pub latest_version: Option<i32>,
    pub scene: Scene,
    pub file_grants: Vec<FrozenMotionFile>,
}

/// Central Motion write admission. Capability is checked first so a disabled workspace never
/// reveals validation details; existing cuts require the exact latest base under lock and a
/// stale or missing base is a typed conflict/invalid request.
pub async fn admit_motion_write(
    conn: &mut PgConnection,
    request: MotionWriteRequest<'_>,
) -> Result<AdmittedMotionWrite, ApiError> {
    if !MotionSwitches::from_env(request.tenant_id).is_enabled(request.capability) {
        return Err(ApiError::new(ErrorCode::MotionDisabled));
    }
    let latest_version = match request.target {
        MotionWriteTarget::NewPrism => None,
        MotionWriteTarget::ExistingPrism {
            prism_id,
            expected_base_version,
        } => {
            let row: Option<(String, i32)> = sqlx::query_as(
                "SELECT kind, latest_version FROM prisms \
                 WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE",
            )
            .bind(request.tenant_id)
            .bind(prism_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            let Some((kind, latest)) = row else {
                return Err(ApiError::new(ErrorCode::NotFound));
            };
            if kind != "motion" {
                return Err(ApiError::new(ErrorCode::InvalidRequest));
            }
            let Some(expected) = expected_base_version else {
                return Err(ApiError::new(ErrorCode::InvalidRequest));
            };
            if expected != latest {
                return Err(ApiError::new(ErrorCode::PrismConflict)
                    .details(json!({ "latestVersion": latest })));
            }
            Some(latest)
        }
    };
    let scene = agents_prism::validate_scene(
        request.body.as_bytes(),
        agents_prism::ValidateOptions {
            max_schema: motion_max_schema(),
        },
    )
    .map_err(|err| {
        ApiError::new(ErrorCode::MotionInvalid)
            .details(json!({ "code": err.code(), "path": err.path() }))
    })?;
    let file_grants = resolve_scene_file_grants(
        conn,
        request.tenant_id,
        request.actor_user_id,
        &scene,
        request.carry_from,
    )
    .await
    .map_err(MotionFileError::into_api)?;
    Ok(AdmittedMotionWrite {
        latest_version,
        scene,
        file_grants,
    })
}

/// Eligibility for export, sharing, proposals and other consumers of an immutable cut.
pub async fn require_eligible_motion_version(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<(), ApiError> {
    let status: Option<String> = sqlx::query_scalar(
        "SELECT validation_status FROM prism_versions \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    match status.as_deref() {
        Some("ok") => Ok(()),
        Some(_) => {
            Err(ApiError::new(ErrorCode::Conflict).message("This version is not validated yet."))
        }
        None => Err(ApiError::new(ErrorCode::NotFound)),
    }
}

/// Authorizes a replacement asset operation for an acting user before any metadata is used.
pub async fn authorize_motion_replacement(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    op: &serde_json::Value,
) -> Result<(), ApiError> {
    super::files::authorize_replacement_asset(conn, tenant_id, actor, op)
        .await
        .map(|_| ())
        .map_err(MotionFileError::into_api)
}

/// Authorizes one storyboard asset reference for the acting user and intended use.
pub async fn authorize_storyboard_file(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor: Uuid,
    file_id: Uuid,
    use_: MotionFileUse,
) -> Result<super::files::AuthorizedMotionFile, MotionFileError> {
    authorize_file_for_actor(conn, tenant_id, actor, file_id, use_).await
}
