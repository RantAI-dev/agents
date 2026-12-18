//! Typed storyboard validation shared by the chat-turn save and the edit route (§3).
//!
//! Every failure is a `400 invalid_request` with one `FieldError` per bad field. Asset references
//! must name approved shared assets or legacy chat attachments the acting user may use; the model
//! never chooses rights or ownership.

use std::collections::BTreeSet;

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode, FieldError};
use uuid::Uuid;

use super::motion_storyboard_dto::{MotionStoryboardAudio, MotionStoryboardShot};
use crate::routes_assets::motion::{is_shared_asset, load_motion_asset_media};

pub(crate) const MAX_STORYBOARD_SHOTS: usize = 24;
pub(crate) const MAX_SHOT_COPY_CHARS: usize = 2_000;
pub(crate) const MAX_SHOT_NOTES_CHARS: usize = 1_000;
pub(crate) const MAX_ASSUMPTIONS: usize = 20;
pub(crate) const MAX_ASSUMPTION_CHARS: usize = 500;
pub(crate) const MAX_ASSET_REFS_PER_SHOT: usize = 16;
pub(crate) const MIN_DURATION_FRAMES: i64 = 90;
pub(crate) const MAX_DURATION_FRAMES: i64 = 1_800;

fn invalid(field: impl Into<String>, code: &'static str, message: &str) -> FieldError {
    FieldError::new(field, code, message)
}

fn valid_shot_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && id.len() <= 64
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-')
}

fn valid_text(value: &str, max_chars: usize) -> bool {
    let len = value.chars().count();
    !value.trim().is_empty() && len <= max_chars
}

fn asset_field_error(err: ApiError, field: &str) -> Result<FieldError, ApiError> {
    match err.code {
        ErrorCode::Internal => Err(err),
        ErrorCode::NotFound => Ok(invalid(
            field,
            "not_found",
            "The asset is not available in this workspace.",
        )),
        ErrorCode::PermissionDenied => Ok(invalid(
            field,
            "invalid_value",
            "This asset is reference-only and cannot be placed.",
        )),
        ErrorCode::Conflict => Ok(invalid(
            field,
            "invalid_value",
            "This asset is still being processed for placement.",
        )),
        ErrorCode::UnsupportedMediaType => Ok(invalid(
            field,
            "invalid_value",
            "A shot asset must be a verified image upload.",
        )),
        ErrorCode::PayloadTooLarge => Ok(invalid(
            field,
            "out_of_range",
            "This image exceeds the per-shot pixel limit.",
        )),
        _ => Ok(invalid(
            field,
            "not_found",
            "The asset is not available in this workspace.",
        )),
    }
}

/// Validates the typed content and checks every referenced asset exists in the tenant. Returns
/// every field error at once so the editor can fix the whole form in one pass.
#[allow(
    clippy::too_many_arguments,
    reason = "storyboard validation checks every typed content field with its persisted actor"
)]
pub(crate) async fn validate_storyboard_content(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    title: &str,
    shots: &[MotionStoryboardShot],
    audio: &MotionStoryboardAudio,
    assumptions: &[String],
) -> Result<(), ApiError> {
    let tenant_id = principal.tenant_id.as_uuid();
    let actor_user_id = principal.user_id.as_uuid();
    let mut errors: Vec<FieldError> = Vec::new();
    if !valid_text(title, 200) {
        errors.push(invalid(
            "/title",
            "invalid_value",
            "Title must be 1 to 200 characters.",
        ));
    }
    if shots.is_empty() || shots.len() > MAX_STORYBOARD_SHOTS {
        errors.push(invalid(
            "/shots",
            "out_of_range",
            "A storyboard needs 1 to 24 shots.",
        ));
    }
    let mut seen_ids = BTreeSet::new();
    let mut total_frames: i64 = 0;
    let mut referenced: Vec<(Uuid, String)> = Vec::new();
    let mut referenced_assets: Vec<(Uuid, String)> = Vec::new();
    let mut audio_file: Option<(Uuid, String)> = None;
    for (index, shot) in shots.iter().enumerate() {
        let base = format!("/shots/{index}");
        if !valid_shot_id(&shot.id) {
            errors.push(invalid(
                format!("{base}/id"),
                "invalid_value",
                "Shot id must match ^[a-z][a-z0-9_-]{0,63}$.",
            ));
        } else if !seen_ids.insert(shot.id.as_str()) {
            errors.push(invalid(
                format!("{base}/id"),
                "duplicate",
                "Shot ids must be unique.",
            ));
        }
        if !valid_text(&shot.copy, MAX_SHOT_COPY_CHARS) {
            errors.push(invalid(
                format!("{base}/copy"),
                "invalid_value",
                "Copy must be 1 to 2000 characters.",
            ));
        }
        if shot.duration_frames <= 0 {
            errors.push(invalid(
                format!("{base}/durationFrames"),
                "out_of_range",
                "Duration must be a positive integer.",
            ));
        } else {
            total_frames = total_frames.saturating_add(shot.duration_frames);
        }
        if shot.notes.chars().count() > MAX_SHOT_NOTES_CHARS {
            errors.push(invalid(
                format!("{base}/notes"),
                "too_long",
                "Notes must be at most 1000 characters.",
            ));
        }
        if shot.asset_refs.len() > MAX_ASSET_REFS_PER_SHOT {
            errors.push(invalid(
                format!("{base}/assetRefs"),
                "too_long",
                "A shot may reference at most 16 assets.",
            ));
        }
        for (ref_index, file_id) in shot.asset_refs.iter().enumerate() {
            let field = format!("{base}/assetRefs/{ref_index}");
            if is_shared_asset(tx, tenant_id, *file_id).await? {
                referenced_assets.push((*file_id, field));
            } else {
                referenced.push((*file_id, field));
            }
        }
    }
    if !shots.is_empty() && !(MIN_DURATION_FRAMES..=MAX_DURATION_FRAMES).contains(&total_frames) {
        errors.push(invalid(
            "/shots",
            "out_of_range",
            "Total duration must be between 90 and 1800 frames.",
        ));
    }
    match audio.choice.as_str() {
        "none" => {
            if audio.file_id.is_some() || audio.title.is_some() || audio.license.is_some() {
                errors.push(invalid(
                    "/audio",
                    "invalid_value",
                    "An unlicensed storyboard cannot name audio.",
                ));
            }
        }
        "licensed" => {
            if let Some(file_id) = audio.file_id {
                audio_file = Some((file_id, "/audio/fileId".to_owned()));
            } else {
                errors.push(invalid(
                    "/audio/fileId",
                    "required",
                    "A licensed audio choice requires an approved file.",
                ));
            }
            if !audio
                .title
                .as_deref()
                .is_some_and(|value| valid_text(value, 200))
            {
                errors.push(invalid(
                    "/audio/title",
                    "invalid_value",
                    "Audio title must be 1 to 200 characters.",
                ));
            }
            if !audio
                .license
                .as_deref()
                .is_some_and(|value| valid_text(value, 200))
            {
                errors.push(invalid(
                    "/audio/license",
                    "invalid_value",
                    "Audio licence must be 1 to 200 characters.",
                ));
            }
        }
        _ => errors.push(invalid(
            "/audio/choice",
            "invalid_value",
            "Audio choice must be none or licensed.",
        )),
    }
    if assumptions.len() > MAX_ASSUMPTIONS {
        errors.push(invalid(
            "/assumptions",
            "too_long",
            "At most 20 assumptions are allowed.",
        ));
    }
    for (index, assumption) in assumptions.iter().enumerate() {
        if !valid_text(assumption, MAX_ASSUMPTION_CHARS) {
            errors.push(invalid(
                format!("/assumptions/{index}"),
                "invalid_value",
                "An assumption must be 1 to 500 characters.",
            ));
        }
    }
    if !errors.is_empty() {
        return Err(ApiError::invalid(errors));
    }
    for (asset_id, field) in referenced_assets {
        if let Err(err) = load_motion_asset_media(tx, tenant_id, actor_user_id, asset_id).await {
            errors.push(asset_field_error(err, &field)?);
        }
    }
    if let Some((file_id, field)) = audio_file {
        referenced.push((file_id, field));
    }
    let unique_ids: Vec<Uuid> = referenced
        .iter()
        .map(|(id, _)| *id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !unique_ids.is_empty() {
        let found: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, kind FROM chat_attachments WHERE tenant_id = $1 AND id = ANY($2) AND user_id = $3 AND NOT is_incognito AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(tenant_id)
        .bind(&unique_ids)
        .bind(actor_user_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let found_kinds: std::collections::BTreeMap<Uuid, String> = found.into_iter().collect();
        for (file_id, field) in referenced {
            match found_kinds.get(&file_id) {
                None => errors.push(invalid(
                    field,
                    "not_found",
                    "The asset is not available in this workspace.",
                )),
                Some(kind) if field == "/audio/fileId" && kind != "audio" => errors.push(invalid(
                    field,
                    "invalid_value",
                    "The audio file must be an audio upload.",
                )),
                Some(kind) if field != "/audio/fileId" && kind != "image" => errors.push(invalid(
                    field,
                    "invalid_value",
                    "A shot asset must be an image upload.",
                )),
                Some(_) => {}
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(ApiError::invalid(errors))
    }
}
