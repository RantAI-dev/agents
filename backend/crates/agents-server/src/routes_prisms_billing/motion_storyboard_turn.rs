//! Chat-turn persistence for Motion storyboards: the agent returns the typed storyboard inside a
//! `motion` artifact, and the finished turn stores it durably before the creator confirms it (§3).

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode};
use agents_storage::ObjectStore;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::motion_storyboard_dto::{MotionStoryboardAudio, MotionStoryboardShot};
use super::motion_storyboard_validate::validate_storyboard_content;
use crate::routes_assets::motion::{MotionTurnScope, resolve_storyboard_value_refs};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoryboardBody {
    title: String,
    shots: Vec<MotionStoryboardShot>,
    audio: MotionStoryboardAudio,
    assumptions: Vec<String>,
}

async fn validated_storyboard(
    tx: &mut TenantTx<'_>,
    storage: &ObjectStore,
    principal: &Principal,
    scope: MotionTurnScope,
    body: &str,
) -> Result<StoryboardBody, ApiError> {
    let mut value: Value = serde_json::from_str(body).map_err(|_| {
        ApiError::new(ErrorCode::InvalidRequest).message("Invalid storyboard JSON.")
    })?;
    resolve_storyboard_value_refs(tx, storage, principal, scope, &mut value).await?;
    let parsed: StoryboardBody = serde_json::from_value(value).map_err(|_| {
        ApiError::new(ErrorCode::InvalidRequest).message("Invalid storyboard JSON.")
    })?;
    validate_storyboard_content(
        tx,
        principal,
        &parsed.title,
        &parsed.shots,
        &parsed.audio,
        &parsed.assumptions,
    )
    .await?;
    Ok(parsed)
}

// A tool-free follow-up must produce a usable card before it is shown. Save checks again
// because an attachment grant can change between the last delta and the commit.
pub(crate) async fn validate_followup(
    state: &crate::AppState,
    principal: &Principal,
    scope: MotionTurnScope,
    body: &str,
) -> Result<(), ApiError> {
    let mut tx = super::shared::tenant_tx_for_actor(state, &principal.actor()).await?;
    validated_storyboard(&mut tx, &state.storage, principal, scope, body).await?;
    tx.commit()
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))
}

/// True only for a Motion artifact whose JSON is a storyboard (no scene `scenes` list).
pub(crate) fn is_storyboard_body(body: &str) -> bool {
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    object.contains_key("shots") && !object.contains_key("scenes")
}

/// Persists one storyboard parsed from a finished assistant message. Invalid model output is
/// rejected here and never stored; the caller logs the failure without failing the turn.
#[allow(
    clippy::too_many_arguments,
    reason = "mirrors the stored turn identity, design pin and model provenance"
)]
pub(crate) async fn save_turn_storyboard(
    tx: &mut TenantTx<'_>,
    storage: &ObjectStore,
    principal: &Principal,
    chat_id: Uuid,
    run_id: Uuid,
    message_id: Uuid,
    ordinal: i32,
    body: &str,
    design_system_id: Option<Uuid>,
    design_snapshot: Option<Value>,
    model: &str,
) -> Result<(), ApiError> {
    super::motion_gate::require_motion_capability(
        agents_worker::motion::MotionCapability::Authoring,
        principal.tenant_id,
    )?;
    let tenant = principal.tenant_id.as_uuid();
    let scope = MotionTurnScope {
        run_id: Some(run_id),
        chat_id: Some(chat_id),
        message_id: Some(message_id),
    };
    let parsed = validated_storyboard(tx, storage, principal, scope, body).await?;
    let shots_json =
        serde_json::to_value(&parsed.shots).map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let audio_json =
        serde_json::to_value(&parsed.audio).map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let assumptions_json = serde_json::to_value(&parsed.assumptions)
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    sqlx::query(
        "INSERT INTO prism_motion_storyboards \
           (id, tenant_id, chat_id, message_id, ordinal, owner_user_id, title, shots_json, \
            audio_json, assumptions_json, design_system_id, design_snapshot_json, model) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) \
         ON CONFLICT (tenant_id, chat_id, message_id, ordinal) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tenant)
    .bind(chat_id)
    .bind(message_id)
    .bind(ordinal)
    .bind(principal.user_id.as_uuid())
    .bind(parsed.title.trim())
    .bind(shots_json)
    .bind(audio_json)
    .bind(assumptions_json)
    .bind(design_system_id)
    .bind(design_snapshot)
    .bind(model)
    .execute(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(())
}
