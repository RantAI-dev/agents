//! Chat-model tools: `list_image_models` and the proposal-only `generate_image` tool.

use agents_auth::sessions::{ActorRef, Principal};
use agents_kernel::{ErrorCode, format_iso_utc};
use agents_runtime::image_generation::{
    ImageGenerationRequestSpec, ImageSettingsPatch, resolve_settings, valid_reference_handle,
    validate_and_quote,
};
use serde_json::{Value, json};
use sqlx::types::Json;
use uuid::Uuid;

use super::catalog::{ResolvedModel, cost_tiers, load_enabled_models, load_workspace_settings};
use super::dto::{ImageProposalDto, ImageSettingsDto};
use super::store::create_proposal_with_quote;
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx_for_actor;
use crate::routes_workspace::kb_tool_output::ToolExecOutput;

pub(crate) const LIST_IMAGE_MODELS: &str = "list_image_models";
pub(crate) const GENERATE_IMAGE: &str = "generate_image";

const GENERATE_ARGUMENTS: &[&str] = &[
    "purpose",
    "prompt",
    "aspectRatio",
    "placement",
    "referenceHandles",
    "model",
    "settings",
];
const SETTING_KEYS: &[&str] = &["size", "background", "seed", "negativePrompt"];

#[must_use]
pub(crate) fn is_image_tool(name: &str) -> bool {
    matches!(name, LIST_IMAGE_MODELS | GENERATE_IMAGE)
}

#[must_use]
pub(crate) fn image_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": LIST_IMAGE_MODELS,
                "description": "List image-generation models enabled for this workspace with their capabilities and a relative cost tier. Never exposes raw prices or provider credentials.",
                "parameters": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": GENERATE_IMAGE,
                "description": "Propose one generated image for explicit user approval. This creates a single-use proposal and quote; it never calls a provider or reserves credits. The user approves in chat before any work starts. Ask for a missing real screenshot, logo or product photo instead of inventing one.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "purpose": { "type": "string", "description": "Short purpose of the image, for example background, illustration or logo_plate." },
                        "prompt": { "type": "string", "description": "Editable prompt shown to the user before approval." },
                        "aspectRatio": { "type": "string", "description": "Requested aspect ratio declared by the chosen model." },
                        "placement": { "type": "string", "description": "Optional intended placement, for example Landing page hero." },
                        "referenceHandles": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Optional turn-local asset handles such as asset:a1. Requires the chosen model to accept references and user opt-in."
                        },
                        "model": { "type": "string", "description": "Optional catalog model key. Defaults to the user's default, then the workspace default." },
                        "settings": {
                            "type": "object",
                            "description": "Optional model settings. Unknown keys and unsupported values are rejected with allowed values.",
                            "properties": {
                                "size": { "type": "string" },
                                "background": { "type": "string", "enum": ["opaque", "transparent"] },
                                "seed": { "type": ["integer", "null"] },
                                "negativePrompt": { "type": ["string", "null"] }
                            },
                            "additionalProperties": false
                        }
                    },
                    "required": ["purpose", "prompt", "aspectRatio"],
                    "additionalProperties": false
                }
            }
        }),
    ]
}

fn tool_ok(summary: &str, payload: Value) -> ToolExecOutput {
    ToolExecOutput {
        ok: true,
        summary: summary.to_owned(),
        payload,
        new_citations: Vec::new(),
    }
}

fn tool_fail(summary: &str, payload: Value) -> ToolExecOutput {
    ToolExecOutput {
        ok: false,
        summary: summary.to_owned(),
        payload,
        new_citations: Vec::new(),
    }
}

fn invalid_payload(error: &str, message: &str) -> Value {
    json!({
        "error": error,
        "message": message,
        "instruction": "Correct the arguments once and retry, or answer without image generation.",
    })
}

fn settings_error_payload(
    fields: &[agents_runtime::image_generation::UnsupportedSetting],
) -> Value {
    json!({
        "error": "unsupported_setting",
        "fields": fields,
        "instruction": "Use only the allowed values returned for each field, then retry once.",
    })
}

fn reference_error_payload(code: ErrorCode) -> Value {
    let (error, message) = match code {
        ErrorCode::PermissionDenied => (
            "reference_not_allowed",
            "A reference image is marked reference-only or cannot be sent to an image provider.",
        ),
        ErrorCode::Conflict => (
            "reference_not_ready",
            "A reference image is still being processed.",
        ),
        ErrorCode::UnsupportedMediaType => (
            "reference_unavailable",
            "A reference image could not be verified for use.",
        ),
        ErrorCode::PayloadTooLarge => (
            "reference_unavailable",
            "A reference image is larger than the model accepts.",
        ),
        _ => (
            "reference_unavailable",
            "Reference image handles cannot be resolved in this conversation yet.",
        ),
    };
    json!({
        "error": error,
        "message": message,
        "instruction": "Propose a text-only image, choose another reference, or use an existing image.",
    })
}

async fn chat_owned(
    state: &AppState,
    actor: &ActorRef,
    chat_id: Uuid,
) -> Result<bool, agents_kernel::ApiError> {
    let mut tx = tenant_tx_for_actor(state, actor).await?;
    let owned: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM chat_sessions \
         WHERE tenant_id = $1 AND id = $2 AND user_id = $3 \
           AND deleted_at IS NULL AND NOT is_incognito \
           AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(actor.tenant_id.as_uuid())
    .bind(chat_id)
    .bind(actor.user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| agents_kernel::ApiError::new(agents_kernel::ErrorCode::Internal))?;
    Ok(owned.is_some())
}

async fn load_user_defaults(
    tx: &mut agents_db::TenantTx<'_>,
    actor: &ActorRef,
) -> Result<(Option<String>, ImageSettingsPatch), agents_kernel::ApiError> {
    let preferences: Option<Json<Value>> = sqlx::query_scalar(
        "SELECT preferences_json FROM user_personalization \
         WHERE tenant_id = $1 AND user_id = $2",
    )
    .bind(actor.tenant_id.as_uuid())
    .bind(actor.user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| agents_kernel::ApiError::new(agents_kernel::ErrorCode::Internal))?;
    let Some(prefs) = preferences else {
        return Ok((None, ImageSettingsPatch::default()));
    };
    let default_model = prefs
        .0
        .get("defaultImageModel")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let patch = prefs
        .0
        .get("imageGenerationSettings")
        .cloned()
        .and_then(|value| serde_json::from_value::<ImageSettingsPatch>(value).ok())
        .unwrap_or_default();
    Ok((default_model, patch))
}

fn choose_model<'a>(
    models: &'a [ResolvedModel],
    explicit: Option<&str>,
    user_default: Option<&str>,
) -> Option<&'a ResolvedModel> {
    if let Some(key) = explicit {
        return models.iter().find(|model| model.entry.key == key);
    }
    if let Some(key) = user_default
        && let Some(found) = models.iter().find(|model| model.entry.key == key)
    {
        return Some(found);
    }
    models
        .iter()
        .find(|model| model.is_default)
        .or_else(|| models.first())
}

async fn execute_list(
    state: &AppState,
    actor: &ActorRef,
) -> Result<ToolExecOutput, agents_kernel::ApiError> {
    let mut tx = tenant_tx_for_actor(state, actor).await?;
    let models = load_enabled_models(&mut tx, actor.tenant_id).await?;
    let tiers = cost_tiers(&models);
    let items: Vec<Value> = models
        .iter()
        .map(|model| {
            json!({
                "key": model.entry.key,
                "displayName": model.entry.display_name,
                "strengthNote": model.entry.strength_note,
                "capabilities": {
                    "supportsTextToImage": model.entry.capabilities.supports_text_to_image,
                    "supportsReferenceInput": model.entry.capabilities.supports_reference_input,
                    "maxReferences": model.entry.capabilities.max_references,
                    "supportsTransparentBackground": model.entry.capabilities.supports_transparent_background,
                    "aspectRatios": model.entry.capabilities.aspect_ratios,
                    "sizeTiers": model.entry.capabilities.size_tiers,
                    "supportsSeed": model.entry.capabilities.supports_seed,
                    "supportsNegativePrompt": model.entry.capabilities.supports_negative_prompt,
                    "maxPromptLength": model.entry.capabilities.max_prompt_length,
                },
                "costTier": tiers.get(&model.entry.key).map(|tier| tier.as_str()).unwrap_or("medium"),
                "isDefault": model.is_default,
                "releaseState": model.entry.release_state,
            })
        })
        .collect();
    tx.commit()
        .await
        .map_err(|_| agents_kernel::ApiError::new(agents_kernel::ErrorCode::Internal))?;
    Ok(tool_ok(
        "Listed enabled image models",
        json!({ "models": items }),
    ))
}

fn required_string(args: &Value, name: &str) -> Option<String> {
    args.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

struct ParsedArgs {
    purpose: String,
    prompt: String,
    aspect_ratio: String,
    placement: Option<String>,
    model: Option<String>,
    reference_handles: Vec<String>,
    settings_patch: ImageSettingsPatch,
}

fn parse_generate_args(args: &Value) -> Result<ParsedArgs, Value> {
    let Some(object) = args.as_object() else {
        return Err(invalid_payload(
            "invalid_arguments",
            "generate_image expects a JSON object.",
        ));
    };
    let unknown: Vec<&String> = object
        .keys()
        .filter(|key| !GENERATE_ARGUMENTS.contains(&key.as_str()))
        .collect();
    if !unknown.is_empty() {
        return Err(json!({
            "error": "unknown_argument",
            "keys": unknown,
            "allowed": GENERATE_ARGUMENTS,
            "instruction": "Remove unknown arguments and retry once.",
        }));
    }
    let Some(purpose) = required_string(args, "purpose") else {
        return Err(invalid_payload("invalid_arguments", "purpose is required."));
    };
    let Some(prompt) = required_string(args, "prompt") else {
        return Err(invalid_payload("invalid_arguments", "prompt is required."));
    };
    let Some(aspect_ratio) = required_string(args, "aspectRatio") else {
        return Err(invalid_payload(
            "invalid_arguments",
            "aspectRatio is required.",
        ));
    };
    let placement = match args.get("placement") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
        Some(_) => {
            return Err(invalid_payload(
                "invalid_arguments",
                "placement must be a string.",
            ));
        }
    };
    let model = match args.get("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(key)) => Some(key.trim().to_owned()).filter(|key| !key.is_empty()),
        Some(_) => {
            return Err(invalid_payload(
                "invalid_arguments",
                "model must be a string.",
            ));
        }
    };
    let reference_handles = match args.get("referenceHandles") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut handles = Vec::with_capacity(items.len());
            for item in items {
                let Some(handle) = item.as_str() else {
                    return Err(invalid_payload(
                        "invalid_arguments",
                        "referenceHandles must contain strings.",
                    ));
                };
                if !valid_reference_handle(handle) {
                    return Err(json!({
                        "error": "unsupported_setting",
                        "fields": [{
                            "field": "referenceHandles",
                            "allowed": {"pattern": "^asset:a[1-9][0-9]{0,5}$"},
                            "message": "Reference handles must be turn-local asset handles."
                        }],
                        "instruction": "Use only valid turn-local handles, then retry once.",
                    }));
                }
                handles.push(handle.to_owned());
            }
            handles
        }
        Some(_) => {
            return Err(invalid_payload(
                "invalid_arguments",
                "referenceHandles must be an array.",
            ));
        }
    };
    let settings_patch = match args.get("settings") {
        None | Some(Value::Null) => ImageSettingsPatch::default(),
        Some(value) => serde_json::from_value::<ImageSettingsPatch>(value.clone()).map_err(|_| {
            json!({
                "error": "unknown_setting",
                "allowed": SETTING_KEYS,
                "instruction": "Use only supported setting keys and value types, then retry once.",
            })
        })?,
    };
    Ok(ParsedArgs {
        purpose,
        prompt,
        aspect_ratio,
        placement,
        model,
        reference_handles,
        settings_patch,
    })
}

async fn execute_generate(
    state: &AppState,
    actor: &ActorRef,
    chat_id: Uuid,
    args: &Value,
) -> Result<ToolExecOutput, agents_kernel::ApiError> {
    let parsed = match parse_generate_args(args) {
        Ok(parsed) => parsed,
        Err(payload) => return Ok(tool_fail("Invalid generate_image arguments", payload)),
    };
    let mut tx = tenant_tx_for_actor(state, actor).await?;
    let models = load_enabled_models(&mut tx, actor.tenant_id).await?;
    if models.is_empty() {
        return Ok(tool_fail(
            "Image generation is disabled",
            json!({
                "error": "image_generation_disabled",
                "message": "Image generation is not enabled for this workspace.",
                "instruction": "Continue without image generation or ask the user to use an existing image.",
            }),
        ));
    }
    let (user_default, user_settings) = load_user_defaults(&mut tx, actor).await?;
    let Some(model) = choose_model(&models, parsed.model.as_deref(), user_default.as_deref())
    else {
        let allowed: Vec<&str> = models
            .iter()
            .map(|model| model.entry.key.as_str())
            .collect();
        return Ok(tool_fail(
            "Image model unavailable",
            json!({
                "error": "model_unavailable",
                "allowed": allowed,
                "message": "The selected image model is not enabled for this workspace.",
                "instruction": "Retry once with an enabled model key or omit model.",
            }),
        ));
    };
    let workspace = load_workspace_settings(&mut tx, actor.tenant_id).await?;
    let workspace_patch =
        serde_json::from_value::<ImageSettingsPatch>(workspace.default_settings_json.clone())
            .unwrap_or_default();
    let merged = parsed
        .settings_patch
        .overlay(&user_settings)
        .overlay(&workspace_patch);
    let settings = match resolve_settings(&model.entry.capabilities, &merged) {
        Ok(settings) => settings,
        Err(error) => {
            return Ok(tool_fail(
                "Unsupported image setting",
                settings_error_payload(&error.fields),
            ));
        }
    };
    let spec = ImageGenerationRequestSpec {
        purpose: parsed.purpose,
        prompt: parsed.prompt,
        aspect_ratio: parsed.aspect_ratio,
        placement: parsed.placement,
        reference_handles: parsed.reference_handles,
        model_key: model.entry.key.clone(),
        settings,
    };
    let calculation = match validate_and_quote(&model.entry, &model.rate, &spec) {
        Ok(calculation) => calculation,
        Err(error) => {
            return Ok(tool_fail(
                "Unsupported image request",
                settings_error_payload(&error.fields),
            ));
        }
    };
    if !spec.reference_handles.is_empty() {
        let principal = Principal::background(*actor);
        if let Err(error) = super::references::resolve_generation_references(
            &mut tx,
            &principal,
            chat_id,
            &spec.reference_handles,
        )
        .await
        {
            return Ok(tool_fail(
                "Reference images unavailable",
                reference_error_payload(error.code),
            ));
        }
    }
    let (proposal_id, quote_id, expires_at) =
        create_proposal_with_quote(&mut tx, actor.user_id, chat_id, &spec, &calculation).await?;
    tx.commit()
        .await
        .map_err(|_| agents_kernel::ApiError::new(agents_kernel::ErrorCode::Internal))?;
    Ok(tool_ok(
        "Image generation proposed; awaiting approval",
        json!({
            "status": "proposed",
            "proposalId": proposal_id,
            "quoteId": quote_id,
            "model": model.entry.key,
            "modelDisplayName": model.entry.display_name,
            "purpose": spec.purpose,
            "prompt": spec.prompt,
            "aspectRatio": spec.aspect_ratio,
            "placement": spec.placement,
            "referenceHandles": spec.reference_handles,
            "settings": spec.settings,
            "maxCredits": calculation.quote.max_credits,
            "expiresAt": format_iso_utc(expires_at),
            "message": "The user now sees an approval card with the prompt, model, settings and cost. Nothing is generated or charged until they approve. Reply in one short sentence; do not repeat the card details or any ids.",
        }),
    ))
}

/// Extracts the client-only proposal card from a successful `generate_image` tool payload.
///
/// Model-only copy (`modelDisplayName`, `message`, retry instructions) stays out of this object.
#[must_use]
pub(crate) fn image_proposal_event(payload: &Value) -> Option<Value> {
    let proposal_id = payload
        .get("proposalId")
        .and_then(Value::as_str)
        .and_then(|value| Uuid::parse_str(value).ok())?;
    let quote_id = payload
        .get("quoteId")
        .and_then(Value::as_str)
        .and_then(|value| Uuid::parse_str(value).ok())?;
    let quote_expires_at = payload.get("expiresAt").and_then(Value::as_str)?;
    let prompt = payload.get("prompt").and_then(Value::as_str)?;
    let purpose = payload.get("purpose").and_then(Value::as_str)?;
    let aspect_ratio = payload.get("aspectRatio").and_then(Value::as_str)?;
    let model = payload.get("model").and_then(Value::as_str)?;
    let max_credits = payload.get("maxCredits").and_then(Value::as_i64)?;
    let settings = payload
        .get("settings")
        .cloned()
        .and_then(|value| serde_json::from_value::<ImageSettingsDto>(value).ok())?;
    let placement = payload
        .get("placement")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let status = payload
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("proposed");
    let dto = ImageProposalDto {
        proposal_id,
        quote_id,
        quote_expires_at: quote_expires_at.to_owned(),
        prompt: prompt.to_owned(),
        purpose: purpose.to_owned(),
        placement,
        aspect_ratio: aspect_ratio.to_owned(),
        model: model.to_owned(),
        settings,
        max_credits,
        status: status.to_owned(),
    };
    serde_json::to_value(dto).ok()
}

/// Executes either image tool for one chat turn. The model only proposes; approval happens later.
pub(crate) async fn execute_image_tool(
    state: &AppState,
    actor: &ActorRef,
    session_id: Option<Uuid>,
    name: &str,
    args: &Value,
) -> ToolExecOutput {
    let Some(chat_id) = session_id else {
        return tool_fail(
            "No conversation",
            invalid_payload("no_chat", "Image generation needs a saved conversation."),
        );
    };
    match chat_owned(state, actor, chat_id).await {
        Ok(true) => {}
        Ok(false) => {
            return tool_fail(
                "Conversation not found",
                invalid_payload("not_found", "This conversation is not available."),
            );
        }
        Err(_) => {
            return tool_fail(
                "Image generation unavailable",
                invalid_payload(
                    "unavailable",
                    "Image generation is temporarily unavailable.",
                ),
            );
        }
    }
    let result = match name {
        LIST_IMAGE_MODELS => execute_list(state, actor).await,
        GENERATE_IMAGE => execute_generate(state, actor, chat_id, args).await,
        _ => {
            return tool_fail(
                "Unknown tool",
                invalid_payload("unknown_tool", "Unknown image tool."),
            );
        }
    };
    match result {
        Ok(output) => output,
        Err(_) => tool_fail(
            "Image generation unavailable",
            invalid_payload(
                "unavailable",
                "Image generation is temporarily unavailable.",
            ),
        ),
    }
}
