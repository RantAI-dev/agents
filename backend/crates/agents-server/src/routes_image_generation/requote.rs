//! `POST /v1/image-generation-proposals/{id}/quotes`: edit a proposal and issue a fresh quote.

use agents_kernel::{ApiError, ErrorCode, FieldError, format_iso_utc};
use agents_runtime::image_generation::{
    ImageGenerationRequestSpec, ImageSettingsPatch, QUOTE_TTL_SECONDS, UnsupportedSetting,
    resolve_settings, validate_and_quote,
};
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::admission::lock_chat;
use super::catalog::{ResolvedModel, load_enabled_models};
use super::dto::{ImageSettingsDto, RequoteImageGenerationRequest, RequoteImageGenerationResponse};
use super::store::{
    fingerprint, load_latest_quote_for_update, load_proposal_for_update, replace_quote,
    update_proposal_revision,
};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::idempotency;
use crate::routes_prisms_billing::motion_body::parse_json;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

const SETTING_KEYS: &[&str] = &["size", "background", "seed", "negativePrompt"];

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(requote_image_generation))
}

fn unknown_setting_error() -> ApiError {
    ApiError::invalid(vec![FieldError::new(
        "/settings",
        "unknown_setting",
        format!(
            "Use only supported setting keys and value types. Allowed: {}.",
            SETTING_KEYS.join(", ")
        ),
    )])
    .details(json!({
        "reason": "unknown_setting",
        "allowed": SETTING_KEYS,
    }))
}

fn unsupported_setting_error(fields: &[UnsupportedSetting]) -> ApiError {
    let errors = fields
        .iter()
        .map(|field| {
            let pointer = if matches!(
                field.field,
                "size" | "background" | "seed" | "negativePrompt"
            ) {
                format!("/settings/{}", field.field)
            } else {
                format!("/{}", field.field)
            };
            FieldError::new(
                pointer,
                "unsupported_setting",
                format!(
                    "{} Allowed: {}.",
                    field.message,
                    serde_json::to_string(&field.allowed).unwrap_or_else(|_| "none".to_owned())
                ),
            )
        })
        .collect();
    ApiError::invalid(errors).details(json!({
        "reason": "unsupported_setting",
        "fields": fields,
    }))
}

fn model_unavailable_error(models: &[ResolvedModel]) -> ApiError {
    let allowed: Vec<&str> = models
        .iter()
        .map(|model| model.entry.key.as_str())
        .collect();
    ApiError::invalid(vec![FieldError::new(
        "/model",
        "model_unavailable",
        format!(
            "The selected image model is not enabled for this workspace. Allowed: {}.",
            allowed.join(", ")
        ),
    )])
    .details(json!({
        "reason": "model_unavailable",
        "allowed": allowed,
    }))
}

fn conflict_reason(reason: &'static str) -> ApiError {
    ApiError::new(ErrorCode::Conflict).details(json!({ "reason": reason }))
}

fn parse_settings(value: Option<&Value>) -> Result<ImageSettingsPatch, ApiError> {
    match value {
        None | Some(Value::Null) => Ok(ImageSettingsPatch::default()),
        Some(value) => serde_json::from_value::<ImageSettingsPatch>(value.clone())
            .map_err(|_| unknown_setting_error()),
    }
}

#[utoipa::path(
    post,
    path = "/v1/image-generation-proposals/{id}/quotes",
    tag = "image-generation",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Image generation proposal UUID v7")),
    request_body = RequoteImageGenerationRequest,
    responses(
        (status = 200, description = "Fresh quote superseding any previous quote", body = RequoteImageGenerationResponse),
        (status = 400, description = "Invalid settings, prompt, aspect ratio or missing Idempotency-Key"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Proposal not found for this caller"),
        (status = 409, description = "Proposal is no longer editable or idempotency conflict")
    )
)]
async fn requote_image_generation(
    State(state): State<AppState>,
    Path(proposal_id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<RequoteImageGenerationRequest>, JsonRejection>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let body = parse_json(payload)?;
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let key = idempotency::optional_key(&headers)?
            .ok_or_else(|| ApiError::new(ErrorCode::IdempotencyKeyRequired))?;
        let tenant = principal.tenant_id.as_uuid();
        let actor = principal.user_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        let chat_id: Option<Uuid> = sqlx::query_scalar(
            "SELECT chat_id FROM image_generation_proposals \
             WHERE tenant_id = $1 AND id = $2 AND actor_user_id = $3",
        )
        .bind(tenant)
        .bind(proposal_id)
        .bind(actor)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(chat_id) = chat_id else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        lock_chat(&mut tx, actor, chat_id).await?;
        let Some(proposal) = load_proposal_for_update(&mut tx, proposal_id).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if proposal.actor_user_id != actor || proposal.chat_id != chat_id {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let payload_value = serde_json::to_value(&body).map_err(|_| internal())?;
        let scope = idempotency::Scope {
            actor: format!("user:{actor}"),
            action: "image_generation.requote",
            resource: format!("proposal:{proposal_id}"),
            key,
            request_sha256: idempotency::request_hash(&payload_value)?,
        };
        if let Some(replay) = idempotency::begin(tx.conn(), tenant, &scope).await? {
            tx.commit().await.map_err(|_| internal())?;
            return Ok(idempotency::replay_response(replay));
        }
        if proposal.state != "proposed" {
            let reason = if proposal.state == "expired" {
                "quote_expired"
            } else {
                "quote_superseded"
            };
            return Err(conflict_reason(reason));
        }
        let settings_patch = parse_settings(body.settings.as_ref())?;
        let models = load_enabled_models(&mut tx, principal.tenant_id).await?;
        let requested_model = body
            .model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(&proposal.model_key);
        let Some(model) = models
            .iter()
            .find(|model| model.entry.key == requested_model)
        else {
            return Err(model_unavailable_error(&models));
        };
        let prompt = body
            .prompt
            .as_deref()
            .map_or_else(|| proposal.prompt.clone(), |text| text.trim().to_owned());
        let aspect_ratio = body.aspect_ratio.as_deref().map_or_else(
            || proposal.aspect_ratio.clone(),
            |text| text.trim().to_owned(),
        );
        let merged = proposal.settings.apply_patch(&settings_patch);
        let settings = match resolve_settings(&model.entry.capabilities, &merged.as_patch()) {
            Ok(settings) => settings,
            Err(error) => return Err(unsupported_setting_error(&error.fields)),
        };
        let spec = ImageGenerationRequestSpec {
            purpose: proposal.purpose.clone(),
            prompt,
            aspect_ratio,
            placement: proposal.placement.clone(),
            reference_handles: proposal.reference_handles.clone(),
            model_key: model.entry.key.clone(),
            settings,
        };
        let calculation = match validate_and_quote(&model.entry, &model.rate, &spec) {
            Ok(calculation) => calculation,
            Err(error) => return Err(unsupported_setting_error(&error.fields)),
        };
        let Some(latest) = load_latest_quote_for_update(&mut tx, proposal_id).await? else {
            return Err(internal());
        };
        let expires_at = Utc::now() + Duration::seconds(QUOTE_TTL_SECONDS);
        let quote_id = replace_quote(
            &mut tx,
            proposal_id,
            &latest,
            &spec,
            &calculation,
            expires_at,
        )
        .await?;
        let digest = fingerprint(&calculation.canonical_request);
        update_proposal_revision(&mut tx, proposal_id, &spec, &digest, expires_at).await?;
        let response = RequoteImageGenerationResponse {
            quote_id,
            max_credits: calculation.quote.max_credits,
            expires_at: format_iso_utc(expires_at),
            model: spec.model_key.clone(),
            settings: ImageSettingsDto::from(&spec.settings),
            prompt: spec.prompt,
            aspect_ratio: spec.aspect_ratio,
        };
        let value = serde_json::to_value(&response).map_err(|_| internal())?;
        idempotency::store(tx.conn(), tenant, &scope, 200, &value).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::OK, Json(response)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
