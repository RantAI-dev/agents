//! `GET /v1/image-models` and admin `PUT /v1/admin/image-models/{key}`.

use agents_core::authz::AuthzDecision;
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_kernel::{ApiError, ErrorCode, FieldError};
use agents_runtime::image_generation::{ImageCostTier, ImageSettingsPatch, relative_cost_tiers};
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use sqlx::types::Json as Jsonb;
use std::collections::HashSet;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::catalog::WorkspaceImageSettings;
use super::catalog::{cost_tiers, load_admin_models, load_enabled_models, load_workspace_settings};
use super::dto::{
    AdminImageCatalogEntryDto, AdminImageCatalogResponse, AdminImageGenerationSettingsDto,
    AdminImageGenerationSettingsUpdateRequest, AdminImageModelDto, AdminUpdateImageModelRequest,
    ImageCapabilitiesDto, ImageModelDto, ImageModelListResponse,
};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::motion_body::parse_json;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_image_models))
        .routes(routes!(admin_list_image_models))
        .routes(routes!(admin_update_image_model))
        .routes(routes!(admin_get_image_generation_settings))
        .routes(routes!(admin_put_image_generation_settings))
}

#[utoipa::path(
    get,
    path = "/v1/image-models",
    tag = "image-generation",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Caller workspace's enabled image models with capabilities and relative cost tiers", body = ImageModelListResponse),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_image_models(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let models = load_enabled_models(&mut tx, principal.tenant_id).await?;
        let tiers = cost_tiers(&models);
        let data = models
            .iter()
            .map(|model| ImageModelDto {
                key: model.entry.key.clone(),
                display_name: model.entry.display_name.clone(),
                strength_note: model.entry.strength_note.clone(),
                capabilities: ImageCapabilitiesDto::from(&model.entry.capabilities),
                cost_tier: tiers
                    .get(&model.entry.key)
                    .copied()
                    .unwrap_or(agents_runtime::image_generation::ImageCostTier::Medium)
                    .as_str()
                    .to_owned(),
                is_default: model.is_default,
                release_state: model.entry.release_state.clone(),
            })
            .collect();
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(ImageModelListResponse {
            data,
            next_cursor: None,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

async fn require_image_admin(
    tx: &mut agents_db::TenantTx<'_>,
    user_id: agents_kernel::UserId,
    tenant_id: agents_kernel::TenantId,
) -> Result<(), ApiError> {
    let req = AuthzRequest {
        user_id,
        feature_key: "admin".to_owned(),
        permission: "image_models.write".to_owned(),
        resource_kind: "tenant".to_owned(),
        resource_id: tenant_id.as_uuid(),
        required_level: AccessLevel::Admin,
        target_org_unit_id: None,
    };
    match RbacStore::authorize(tx, &req).await {
        Ok(AuthzDecision::Allow) => Ok(()),
        Ok(AuthzDecision::DenyForbidden | AuthzDecision::DenyNotFound) => {
            Err(ApiError::new(ErrorCode::PermissionDenied))
        }
        Err(_) => Err(internal()),
    }
}

#[utoipa::path(
    get,
    path = "/v1/admin/image-models",
    tag = "image-generation",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Every image catalog entry with global and workspace flags, plus workspace caps and default settings", body = AdminImageCatalogResponse),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Workspace admin permission required")
    )
)]
async fn admin_list_image_models(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_image_admin(&mut tx, principal.user_id, principal.tenant_id).await?;
        let models = load_admin_models(&mut tx, principal.tenant_id).await?;
        let workspace = load_workspace_settings(&mut tx, principal.tenant_id).await?;
        let costs: Vec<(String, i64)> = models
            .iter()
            .map(|model| (model.entry.key.clone(), model.max_quote_credits()))
            .collect();
        let tiers = relative_cost_tiers(&costs);
        let data = models
            .iter()
            .map(|model| AdminImageCatalogEntryDto {
                key: model.entry.key.clone(),
                display_name: model.entry.display_name.clone(),
                strength_note: model.entry.strength_note.clone(),
                capabilities: ImageCapabilitiesDto::from(&model.entry.capabilities),
                cost_tier: tiers
                    .get(&model.entry.key)
                    .copied()
                    .unwrap_or(ImageCostTier::Medium)
                    .as_str()
                    .to_owned(),
                is_enabled: model.entry.is_enabled,
                enabled: model.workspace_enabled,
                is_default: model.is_default,
                fallback_order: model.fallback_order,
            })
            .collect();
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(AdminImageCatalogResponse {
            data,
            per_job_credit_cap: workspace.per_job_credit_cap,
            monthly_credit_cap: workspace.monthly_credit_cap,
            default_settings: workspace.default_settings_json,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    put,
    path = "/v1/admin/image-models/{*key}",
    tag = "image-generation",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("key" = String, Path, description = "Catalog model key, for example tokenhub/seedream-image-v5.5")),
    request_body = AdminUpdateImageModelRequest,
    responses(
        (status = 200, description = "Updated workspace model flags", body = AdminImageModelDto),
        (status = 400, description = "No flag supplied"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Workspace admin permission required"),
        (status = 404, description = "Catalog model not found")
    )
)]
async fn admin_update_image_model(
    State(state): State<AppState>,
    Path(key): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<AdminUpdateImageModelRequest>, JsonRejection>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let body = parse_json(payload)?;
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if body.is_enabled.is_none() && body.is_default.is_none() {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        require_image_admin(&mut tx, principal.user_id, principal.tenant_id).await?;
        let exists: Option<String> =
            sqlx::query_scalar("SELECT key FROM image_models WHERE key = $1")
                .bind(&key)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
        if exists.is_none() {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let current: Option<(bool, bool)> = sqlx::query_as(
            "SELECT is_enabled, is_default \
             FROM image_model_workspace_settings WHERE tenant_id = $1 AND model_key = $2",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(&key)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let current_enabled = current.as_ref().is_some_and(|row| row.0);
        let current_default = current.as_ref().is_some_and(|row| row.1);
        let is_enabled = match (body.is_enabled, body.is_default) {
            (Some(false), _) => false,
            (_, Some(true)) => true,
            (Some(enabled), _) => enabled,
            (None, Some(false)) => current_enabled,
            (None, None) => current_enabled,
        };
        let is_default = is_enabled
            && match body.is_default {
                Some(value) => value,
                None => body.is_enabled != Some(false) && current_default,
            };
        if is_default {
            sqlx::query(
                "UPDATE image_model_workspace_settings SET is_default = false, updated_at = now() \
                 WHERE tenant_id = $1 AND model_key <> $2",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(&key)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        }
        sqlx::query(
            "INSERT INTO image_model_workspace_settings \
               (tenant_id, model_key, is_enabled, is_default) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT (tenant_id, model_key) DO UPDATE SET \
               is_enabled = EXCLUDED.is_enabled, \
               is_default = EXCLUDED.is_default, \
               updated_at = now()",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(&key)
        .bind(is_enabled)
        .bind(is_default)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(AdminImageModelDto {
            key,
            is_enabled,
            is_default,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

fn settings_dto(settings: WorkspaceImageSettings) -> AdminImageGenerationSettingsDto {
    AdminImageGenerationSettingsDto {
        per_job_credit_cap: settings.per_job_credit_cap,
        monthly_credit_cap: settings.monthly_credit_cap,
        default_settings: settings.default_settings_json,
        fallback_order: settings.fallback_order,
    }
}

#[utoipa::path(
    get,
    path = "/v1/admin/image-generation/settings",
    tag = "image-generation",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Workspace image-generation caps, default settings and fallback order", body = AdminImageGenerationSettingsDto),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Workspace admin permission required")
    )
)]
async fn admin_get_image_generation_settings(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_image_admin(&mut tx, principal.user_id, principal.tenant_id).await?;
        let settings = load_workspace_settings(&mut tx, principal.tenant_id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(settings_dto(settings)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    put,
    path = "/v1/admin/image-generation/settings",
    tag = "image-generation",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = AdminImageGenerationSettingsUpdateRequest,
    responses(
        (status = 200, description = "Updated workspace image-generation settings", body = AdminImageGenerationSettingsDto),
        (status = 400, description = "Invalid cap, settings or fallback order"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Workspace admin permission required")
    )
)]
async fn admin_put_image_generation_settings(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<AdminImageGenerationSettingsUpdateRequest>, JsonRejection>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let body = parse_json(payload)?;
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_image_admin(&mut tx, principal.user_id, principal.tenant_id).await?;
        if body.per_job_credit_cap.flatten().is_some_and(|cap| cap < 0)
            || body.monthly_credit_cap.flatten().is_some_and(|cap| cap < 0)
        {
            return Err(ApiError::invalid(vec![FieldError::new(
                "/perJobCreditCap",
                "invalid_value",
                "Credit caps must be zero or greater.",
            )]));
        }
        if let Some(settings) = body.default_settings.as_ref().and_then(Option::as_ref)
            && (!settings.is_object()
                || serde_json::from_value::<ImageSettingsPatch>(settings.clone()).is_err())
        {
            return Err(ApiError::invalid(vec![FieldError::new(
                "/defaultSettings",
                "invalid_value",
                "Default settings must be an object with supported image setting keys.",
            )]));
        }
        if let Some(keys) = body.fallback_order.as_ref().and_then(Option::as_ref) {
            let mut seen = HashSet::with_capacity(keys.len());
            if keys.iter().any(|key| !seen.insert(key.as_str())) {
                return Err(ApiError::invalid(vec![FieldError::new(
                    "/fallbackOrder",
                    "invalid_value",
                    "Each fallback model key may appear only once.",
                )]));
            }
            if !keys.is_empty() {
                let enabled: Vec<String> = sqlx::query_scalar(
                    "SELECT s.model_key FROM image_model_workspace_settings s \
                     JOIN image_models m ON m.key = s.model_key \
                     WHERE s.tenant_id = $1 AND s.is_enabled AND m.is_enabled \
                       AND s.model_key = ANY($2)",
                )
                .bind(principal.tenant_id.as_uuid())
                .bind(keys)
                .fetch_all(tx.conn())
                .await
                .map_err(|_| internal())?;
                let enabled: HashSet<&str> = enabled.iter().map(String::as_str).collect();
                let invalid: Vec<&str> = keys
                    .iter()
                    .map(String::as_str)
                    .filter(|key| !enabled.contains(key))
                    .collect();
                if !invalid.is_empty() {
                    return Err(ApiError::invalid(vec![FieldError::new(
                        "/fallbackOrder",
                        "model_unavailable",
                        "Choose only image models enabled for this workspace.",
                    )])
                    .details(json!({
                        "reason": "model_unavailable",
                        "invalidKeys": invalid,
                    })));
                }
            }
        }
        let per_job_present = body.per_job_credit_cap.is_some();
        let monthly_present = body.monthly_credit_cap.is_some();
        let default_present = body.default_settings.is_some();
        let fallback_present = body.fallback_order.is_some();
        let default_json: Option<Jsonb<Value>> = match &body.default_settings {
            Some(Some(value)) => Some(Jsonb(value.clone())),
            Some(None) => Some(Jsonb(json!({}))),
            None => None,
        };
        let fallback_json: Option<Jsonb<Value>> = match &body.fallback_order {
            Some(Some(keys)) => Some(Jsonb(json!(keys))),
            Some(None) => Some(Jsonb(json!([]))),
            None => None,
        };
        sqlx::query(
            "INSERT INTO image_generation_workspace_settings \
               (tenant_id, per_job_credit_cap, monthly_credit_cap, default_settings_json, \
                fallback_order_json) \
             VALUES ($1, $2, $3, COALESCE($4::jsonb, '{}'::jsonb), \
                     COALESCE($5::jsonb, '[]'::jsonb)) \
             ON CONFLICT (tenant_id) DO UPDATE SET \
               per_job_credit_cap = CASE WHEN $6 THEN $2 \
                 ELSE image_generation_workspace_settings.per_job_credit_cap END, \
               monthly_credit_cap = CASE WHEN $7 THEN $3 \
                 ELSE image_generation_workspace_settings.monthly_credit_cap END, \
               default_settings_json = CASE WHEN $8 THEN COALESCE($4::jsonb, '{}'::jsonb) \
                 ELSE image_generation_workspace_settings.default_settings_json END, \
               fallback_order_json = CASE WHEN $9 THEN COALESCE($5::jsonb, '[]'::jsonb) \
                 ELSE image_generation_workspace_settings.fallback_order_json END, \
               updated_at = now()",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(body.per_job_credit_cap.flatten())
        .bind(body.monthly_credit_cap.flatten())
        .bind(default_json)
        .bind(fallback_json)
        .bind(per_job_present)
        .bind(monthly_present)
        .bind(default_present)
        .bind(fallback_present)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        if let Some(keys) = body.fallback_order.as_ref().and_then(Option::as_ref) {
            sqlx::query(
                "UPDATE image_model_workspace_settings s \
                 SET fallback_order = ( \
                   SELECT t.ord::int FROM unnest($2::text[]) WITH ORDINALITY AS t(key, ord) \
                   WHERE t.key = s.model_key \
                 ), updated_at = now() \
                 WHERE s.tenant_id = $1",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(keys)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        } else if matches!(body.fallback_order, Some(None)) {
            sqlx::query(
                "UPDATE image_model_workspace_settings \
                 SET fallback_order = NULL, updated_at = now() \
                 WHERE tenant_id = $1",
            )
            .bind(principal.tenant_id.as_uuid())
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        }
        let settings = load_workspace_settings(&mut tx, principal.tenant_id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(settings_dto(settings)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
