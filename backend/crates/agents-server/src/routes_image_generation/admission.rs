//! `POST /v1/chats/{id}/image-generations`: approve, quote, reserve and enqueue atomically.

use std::collections::BTreeMap;

use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_kernel::{ApiError, ErrorCode, FieldError};
use agents_runtime::image_generation::{
    ImageGenerationRequestSpec, ImagePriceBasis, ImageRateRow, QUOTE_TTL_SECONDS,
    UnsupportedSetting, resolve_settings, validate_and_quote,
};
use agents_worker::image_generation::{CreditReserveError, debits_to_json, reserve_image_credits};
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use sqlx::types::Json as Jsonb;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::catalog::{WorkspaceImageSettings, load_enabled_model, load_workspace_settings};
use super::dto::{CreateImageGenerationRequest, ImageGenerationDto, ImageJobErrorDto};
use super::store::{
    QuoteRow, fingerprint, insert_job_tool_message, load_proposal_for_update,
    load_quote_for_update, replace_quote,
};
use crate::routes_workspace::common::{ApiResult, internal};
use crate::{
    AppState, Edition,
    http::request_id,
    routes_prisms_billing::idempotency,
    routes_prisms_billing::motion_body::parse_json,
    routes_prisms_billing::shared::{authenticate, tenant_tx},
};

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(create_image_generation))
}

fn setting_errors(fields: &[UnsupportedSetting]) -> ApiError {
    ApiError::invalid(
        fields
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
                    "unsupported_value",
                    format!(
                        "{} Allowed: {}.",
                        field.message,
                        serde_json::to_string(&field.allowed).unwrap_or_else(|_| "none".to_owned())
                    ),
                )
            })
            .collect(),
    )
}

async fn lock_chat(tx: &mut TenantTx<'_>, actor: Uuid, chat_id: Uuid) -> Result<(), ApiError> {
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM chat_sessions \
         WHERE tenant_id = $1 AND id = $2 AND user_id = $3 \
           AND deleted_at IS NULL AND NOT is_incognito \
           AND (expires_at IS NULL OR expires_at > now()) FOR UPDATE",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(chat_id)
    .bind(actor)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    found
        .map(|_| ())
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))
}

#[allow(clippy::type_complexity, reason = "sql row tuple")]
async fn load_rate_by_id(
    tx: &mut TenantTx<'_>,
    rate_id: Uuid,
) -> Result<Option<ImageRateRow>, ApiError> {
    let row: Option<(
        Uuid,
        String,
        i64,
        String,
        Option<Jsonb<Value>>,
        Option<i64>,
        Option<i64>,
        bool,
        String,
    )> = sqlx::query_as(
        "SELECT id, model_key, revision, price_basis, per_image_credits_json, \
                per_output_token_micro_credits, worst_case_output_tokens, is_placeholder, note \
         FROM image_model_rates WHERE id = $1",
    )
    .bind(rate_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some((id, model_key, revision, price_basis, per_image, micro, worst, placeholder, note)) =
        row
    else {
        return Ok(None);
    };
    let per_image_credits =
        per_image.and_then(|value| serde_json::from_value::<BTreeMap<String, i64>>(value.0).ok());
    let basis = ImagePriceBasis {
        per_image_credits,
        per_output_token_micro_credits: micro,
        worst_case_output_tokens: worst.and_then(|value| u64::try_from(value).ok()),
    };
    Ok(Some(ImageRateRow {
        id,
        model_key,
        revision,
        price_basis,
        basis,
        is_placeholder: placeholder,
        note,
    }))
}

async fn existing_job_for_proposal(
    tx: &mut TenantTx<'_>,
    proposal_id: Uuid,
) -> Result<Option<Uuid>, ApiError> {
    sqlx::query_scalar(
        "SELECT id FROM image_generation_jobs \
         WHERE tenant_id = $1 AND proposal_id = $2",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(proposal_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

#[allow(clippy::type_complexity, reason = "sql row tuple")]
async fn load_existing_job_dto(
    tx: &mut TenantTx<'_>,
    job_id: Uuid,
    actor: Uuid,
) -> Result<Option<ImageGenerationDto>, ApiError> {
    let row: Option<(
        Uuid,
        String,
        Option<Uuid>,
        i64,
        Option<i64>,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT id, status, output_asset_id, reserved_credits, charged_credits, \
                error_code, error_message \
         FROM image_generation_jobs \
         WHERE tenant_id = $1 AND id = $2 AND actor_user_id = $3",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(job_id)
    .bind(actor)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(row.map(
        |(id, status, asset_id, reserved, charged, error_code, error_message)| {
            let active = matches!(status.as_str(), "queued" | "running");
            ImageGenerationDto {
                id,
                status,
                retry_after_ms: active.then_some(1_000),
                asset_id,
                reserved_credits: reserved,
                charged_credits: charged,
                error: error_code.map(|code| ImageJobErrorDto {
                    code,
                    message: error_message
                        .unwrap_or_else(|| "The image could not be generated.".to_owned()),
                }),
            }
        },
    ))
}

async fn monthly_reserved_or_charged(tx: &mut TenantTx<'_>, tenant: Uuid) -> Result<i64, ApiError> {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM( \
           CASE WHEN status = 'succeeded' THEN COALESCE(charged_credits, 0) \
                ELSE reserved_credits END), 0)::bigint \
         FROM image_generation_jobs \
         WHERE tenant_id = $1 \
           AND created_at >= date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' \
           AND status IN ('queued', 'running', 'succeeded')",
    )
    .bind(tenant)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())
}

async fn check_caps(
    tx: &mut TenantTx<'_>,
    tenant: Uuid,
    workspace: &WorkspaceImageSettings,
    quote_max: i64,
) -> Result<(), ApiError> {
    if workspace
        .per_job_credit_cap
        .is_some_and(|cap| quote_max > cap)
    {
        return Err(ApiError::new(ErrorCode::InsufficientCredits));
    }
    if let Some(cap) = workspace.monthly_credit_cap {
        let used = monthly_reserved_or_charged(tx, tenant).await?;
        if used.saturating_add(quote_max) > cap {
            return Err(ApiError::new(ErrorCode::InsufficientCredits));
        }
    }
    Ok(())
}

#[derive(Clone)]
struct EffectiveQuote {
    id: Uuid,
    max_credits: i64,
    rate: ImageRateRow,
    digest: Vec<u8>,
    price_basis: String,
    rate_revision: i64,
}

async fn resolve_effective_quote(
    tx: &mut TenantTx<'_>,
    proposal: &super::store::ProposalRow,
    quote: &QuoteRow,
    body: &CreateImageGenerationRequest,
) -> Result<
    (
        EffectiveQuote,
        ImageGenerationRequestSpec,
        super::catalog::ResolvedModel,
    ),
    ApiError,
> {
    let requested_model = body
        .model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&proposal.model_key);
    let Some(model) = load_enabled_model(tx, tx.tenant_id(), requested_model).await? else {
        return Err(
            ApiError::new(ErrorCode::Conflict).details(json!({"reason": "model_unavailable"}))
        );
    };
    let candidate_settings = match &body.settings {
        Some(settings) => proposal.settings.apply_patch(&settings.as_patch()),
        None => proposal.settings.clone(),
    };
    let settings_patch = candidate_settings.as_patch();
    let settings = match resolve_settings(&model.entry.capabilities, &settings_patch) {
        Ok(settings) => settings,
        Err(error) => return Err(setting_errors(&error.fields)),
    };
    let spec = ImageGenerationRequestSpec {
        purpose: proposal.purpose.clone(),
        prompt: proposal.prompt.clone(),
        aspect_ratio: proposal.aspect_ratio.clone(),
        placement: proposal.placement.clone(),
        reference_handles: proposal.reference_handles.clone(),
        model_key: model.entry.key.clone(),
        settings,
    };
    let calculation = match validate_and_quote(&model.entry, &model.rate, &spec) {
        Ok(calculation) => calculation,
        Err(error) => return Err(setting_errors(&error.fields)),
    };
    let canonical_changed = calculation.canonical_request != quote.canonical_request;
    if canonical_changed {
        let expires_at = Utc::now() + Duration::seconds(QUOTE_TTL_SECONDS);
        let new_quote_id =
            replace_quote(tx, proposal.id, quote, &spec, &calculation, expires_at).await?;
        let digest = fingerprint(&calculation.canonical_request);
        return Ok((
            EffectiveQuote {
                id: new_quote_id,
                max_credits: calculation.quote.max_credits,
                rate: ImageRateRow {
                    id: calculation.quote.rate_id,
                    model_key: spec.model_key.clone(),
                    revision: calculation.quote.rate_revision,
                    price_basis: calculation.quote.price_basis.clone(),
                    basis: calculation.quote.basis.clone(),
                    is_placeholder: model.rate.is_placeholder,
                    note: model.rate.note.clone(),
                },
                digest,
                price_basis: calculation.quote.price_basis,
                rate_revision: calculation.quote.rate_revision,
            },
            spec,
            model,
        ));
    }
    let Some(rate) = load_rate_by_id(tx, quote.rate_id).await? else {
        return Err(internal());
    };
    Ok((
        EffectiveQuote {
            id: quote.id,
            max_credits: quote.quoted_max_credits,
            rate,
            digest: quote.canonical_fingerprint.clone(),
            price_basis: quote.price_basis.clone(),
            rate_revision: quote.rate_revision,
        },
        spec,
        model,
    ))
}

#[utoipa::path(
    post,
    path = "/v1/chats/{id}/image-generations",
    tag = "image-generation",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Chat session UUID v7")),
    request_body = CreateImageGenerationRequest,
    responses(
        (status = 202, description = "Approved and enqueued image generation job", body = ImageGenerationDto),
        (status = 400, description = "Invalid request or missing Idempotency-Key"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Insufficient credits or quota"),
        (status = 404, description = "Chat or proposal not found"),
        (status = 409, description = "Stale or expired quote, disabled model or idempotency conflict")
    )
)]
async fn create_image_generation(
    State(state): State<AppState>,
    Path(chat_id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<CreateImageGenerationRequest>, JsonRejection>,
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
        lock_chat(&mut tx, actor, chat_id).await?;
        let payload_value = serde_json::to_value(&body).map_err(|_| internal())?;
        let scope = idempotency::Scope {
            actor: format!("user:{actor}"),
            action: "image_generation.create",
            resource: format!("chat:{chat_id}"),
            key,
            request_sha256: idempotency::request_hash(&payload_value)?,
        };
        if let Some(replay) = idempotency::begin(tx.conn(), tenant, &scope).await? {
            return Ok(idempotency::replay_response(replay));
        }
        let Some(proposal) = load_proposal_for_update(&mut tx, body.proposal_id).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if proposal.actor_user_id != actor || proposal.chat_id != chat_id {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        if let Some(job_id) = existing_job_for_proposal(&mut tx, proposal.id).await? {
            let Some(dto) = load_existing_job_dto(&mut tx, job_id, actor).await? else {
                return Err(internal());
            };
            let value = serde_json::to_value(&dto).map_err(|_| internal())?;
            idempotency::store(tx.conn(), tenant, &scope, 202, &value).await?;
            tx.commit().await.map_err(|_| internal())?;
            return Ok((StatusCode::ACCEPTED, Json(dto)).into_response());
        }
        if proposal.state != "proposed" || proposal.expires_at <= Utc::now() {
            return Err(
                ApiError::new(ErrorCode::Conflict).details(json!({"reason": "quote_expired"}))
            );
        }
        let Some(quote) = load_quote_for_update(&mut tx, body.quote_id).await? else {
            return Err(
                ApiError::new(ErrorCode::Conflict).details(json!({"reason": "quote_expired"}))
            );
        };
        if quote.proposal_id != proposal.id
            || quote.expires_at <= Utc::now()
            || quote.superseded_at.is_some()
            || quote.consumed_by_job_id.is_some()
        {
            return Err(
                ApiError::new(ErrorCode::Conflict).details(json!({"reason": "quote_expired"}))
            );
        }
        let (effective, spec, model) =
            resolve_effective_quote(&mut tx, &proposal, &quote, &body).await?;
        let workspace = load_workspace_settings(&mut tx, principal.tenant_id).await?;
        check_caps(&mut tx, tenant, &workspace, effective.max_credits).await?;
        let job_id = Uuid::now_v7();
        let reserved = match reserve_image_credits(
            &mut tx,
            job_id,
            effective.max_credits,
            state.edition == Edition::Cloud,
        )
        .await
        {
            Ok(reserved) => reserved,
            Err(CreditReserveError::InsufficientCredits) => {
                return Err(ApiError::new(ErrorCode::InsufficientCredits));
            }
            Err(CreditReserveError::Db(_)) => return Err(internal()),
        };
        let settings_json = serde_json::to_value(&spec.settings).map_err(|_| internal())?;
        let handles_json = serde_json::to_value(&spec.reference_handles).map_err(|_| internal())?;
        let per_image_json = serde_json::to_value(&effective.rate.basis.per_image_credits)
            .map(|value| {
                if value.is_null() {
                    None
                } else {
                    Some(Jsonb(value))
                }
            })
            .map_err(|_| internal())?;
        let basis = &effective.rate.basis;
        sqlx::query(
            "INSERT INTO image_generation_jobs \
               (id, tenant_id, actor_user_id, chat_id, proposal_id, quote_id, apply_on_success, \
                status, model_key, aspect_ratio, settings_json, prompt, purpose, placement, \
                reference_handles_json, reference_digests_json, request_fingerprint, \
                provider_adapter, provider_model, max_credits, reserved_credits, \
                reservation_debits_json, reservation_status, reservation_id, rate_id, \
                rate_revision, price_basis, per_image_credits_json, \
                per_output_token_micro_credits, worst_case_output_tokens, provider_state) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,'queued',$8,$9,$10,$11,$12,$13,$14,'[]'::jsonb,$15, \
                     $16,$17,$18,$19,$20,$21,$22,$23,$24,$25,$26,$27,$28,'pending')",
        )
        .bind(job_id)
        .bind(tenant)
        .bind(actor)
        .bind(chat_id)
        .bind(proposal.id)
        .bind(effective.id)
        .bind(body.apply_on_success)
        .bind(&spec.model_key)
        .bind(&spec.aspect_ratio)
        .bind(Jsonb(settings_json.clone()))
        .bind(&spec.prompt)
        .bind(&spec.purpose)
        .bind(&spec.placement)
        .bind(Jsonb(handles_json))
        .bind(&effective.digest)
        .bind(model.entry.adapter.as_str())
        .bind(model.entry.provider_model())
        .bind(effective.max_credits)
        .bind(reserved.reserved_credits)
        .bind(Jsonb(debits_to_json(&reserved.debits)))
        .bind(reserved.status)
        .bind(reserved.reservation_id)
        .bind(effective.rate.id)
        .bind(effective.rate_revision)
        .bind(&effective.price_basis)
        .bind(per_image_json)
        .bind(basis.per_output_token_micro_credits)
        .bind(
            basis
                .worst_case_output_tokens
                .and_then(|value| i64::try_from(value).ok()),
        )
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        sqlx::query(
            "UPDATE image_generation_proposals \
             SET state = 'approved', model_key = $3, settings_json = $4, request_fingerprint = $5, \
                 approved_at = now(), approved_by_job_id = $6, updated_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(proposal.id)
        .bind(&spec.model_key)
        .bind(Jsonb(settings_json))
        .bind(&effective.digest)
        .bind(job_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        sqlx::query(
            "UPDATE image_generation_quotes \
             SET consumed_by_job_id = $3, updated_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(effective.id)
        .bind(job_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        insert_job_tool_message(&mut tx, chat_id, job_id, "Image generation queued.").await?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                ip_addr: None,
                request_id: request_id::current(),
                action: "image_generation.approved".to_owned(),
                resource_kind: "image_generation_job".to_owned(),
                resource_id: Some(job_id),
                outcome: AuditOutcome::Allowed,
                metadata: json!({
                    "modelKey": spec.model_key,
                    "reservedCredits": reserved.reserved_credits,
                    "applyOnSuccess": body.apply_on_success,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        let dto = ImageGenerationDto {
            id: job_id,
            status: "queued".to_owned(),
            retry_after_ms: Some(1_000),
            asset_id: None,
            reserved_credits: reserved.reserved_credits,
            charged_credits: None,
            error: None,
        };
        let value = serde_json::to_value(&dto).map_err(|_| internal())?;
        idempotency::store(tx.conn(), tenant, &scope, 202, &value).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::ACCEPTED, Json(dto)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
