//! Server-side entry points for the single Motion write admission path and version eligibility.

use agents_kernel::{ApiError, ErrorCode};
use agents_prism::PrismKind;
use agents_worker::motion::{
    AdmittedMotionWrite, MotionFileError, MotionWriteRequest, MotionWriteTarget,
    admit_motion_write, require_eligible_motion_version as require_eligible,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::motion_gate::require_motion_capability;

/// Derives durable Motion lineage for one version transition; non-Motion Prisms record NULL.
pub(crate) fn motion_lineage_json(
    kind: PrismKind,
    from_version: i32,
    to_version: i32,
    from_body: &str,
    to_body: &str,
    operations: &[Value],
) -> Option<Value> {
    if kind != PrismKind::Motion {
        return None;
    }
    agents_prism::derive_lineage_json(from_version, to_version, from_body, to_body, operations)
}

pub(crate) async fn admit_new_motion_prism(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    body: &str,
    carry_from: Option<(Uuid, i32)>,
) -> Result<AdmittedMotionWrite, ApiError> {
    admit_motion_write(
        conn,
        MotionWriteRequest {
            tenant_id,
            actor_user_id,
            capability: agents_worker::motion::MotionCapability::Authoring,
            target: MotionWriteTarget::NewPrism,
            body,
            carry_from,
        },
    )
    .await
}

pub(crate) async fn admit_existing_motion_prism(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    prism_id: Uuid,
    expected_base_version: Option<i32>,
    body: &str,
    carry_from: Option<(Uuid, i32)>,
) -> Result<AdmittedMotionWrite, ApiError> {
    admit_motion_write(
        conn,
        MotionWriteRequest {
            tenant_id,
            actor_user_id,
            capability: agents_worker::motion::MotionCapability::Authoring,
            target: MotionWriteTarget::ExistingPrism {
                prism_id,
                expected_base_version,
            },
            body,
            carry_from,
        },
    )
    .await
}

pub(crate) async fn admit_storyboard_revision(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    chat_id: Uuid,
    storyboard_id: Uuid,
    expected_revision: i32,
) -> Result<(), ApiError> {
    require_motion_capability(
        agents_worker::motion::MotionCapability::Authoring,
        agents_kernel::TenantId::from_uuid(tenant_id),
    )?;
    if expected_revision <= 0 {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    let row: Option<i32> = sqlx::query_scalar(
        "SELECT revision FROM prism_motion_storyboards \
         WHERE tenant_id = $1 AND chat_id = $2 AND id = $3 FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(chat_id)
    .bind(storyboard_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let Some(latest) = row else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    if latest != expected_revision {
        return Err(ApiError::new(ErrorCode::PrismConflict)
            .message("The storyboard changed. Refresh it and try again.")
            .details(json!({ "latestRevision": latest })));
    }
    Ok(())
}

pub(crate) async fn require_eligible_version(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<(), ApiError> {
    require_eligible(conn, tenant_id, prism_id, version).await
}

pub(crate) async fn authorize_replacement_asset(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    op: &serde_json::Value,
) -> Result<(), ApiError> {
    agents_worker::motion::authorize_replacement_asset(conn, tenant_id, actor_user_id, op)
        .await
        .map(|_| ())
        .map_err(file_error_to_invalid)
}

pub(crate) fn file_error_to_invalid(error: MotionFileError) -> ApiError {
    match error {
        MotionFileError::NotFound => ApiError::new(ErrorCode::InvalidRequest),
        MotionFileError::Internal => ApiError::new(ErrorCode::Internal),
    }
}
