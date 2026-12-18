//! `PUT /v1/me/preferences`: the caller's default image model.

use agents_kernel::{ApiError, FieldError};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use sqlx::types::Json as Jsonb;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::catalog::load_enabled_model;
use super::dto::{PreferencesResponse, PreferencesUpdateRequest};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_preferences))
        .routes(routes!(put_preferences))
}

#[utoipa::path(
    get,
    path = "/v1/me/preferences",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Caller preferences", body = PreferencesResponse),
        (status = 401, description = "Authentication required")
    )
)]
async fn get_preferences(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let prefs: Option<Jsonb<Value>> = sqlx::query_scalar(
            "SELECT preferences_json FROM user_personalization \
             WHERE tenant_id = $1 AND user_id = $2",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let default_image_model = prefs.and_then(|value| {
            value
                .0
                .get("defaultImageModel")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        });
        Ok(Json(PreferencesResponse {
            default_image_model,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    put,
    path = "/v1/me/preferences",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = PreferencesUpdateRequest,
    responses(
        (status = 200, description = "Updated caller preferences", body = PreferencesResponse),
        (status = 400, description = "Selected image model is not enabled for this workspace"),
        (status = 401, description = "Authentication required")
    )
)]
async fn put_preferences(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<PreferencesUpdateRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let default_model = body
            .default_image_model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        if let Some(key) = &default_model
            && load_enabled_model(&mut tx, principal.tenant_id, key)
                .await?
                .is_none()
        {
            return Err(ApiError::invalid(vec![FieldError::new(
                "/defaultImageModel",
                "invalid_value",
                "Choose an enabled image model for this workspace.",
            )]));
        }
        let value = match &default_model {
            Some(key) => Value::String(key.clone()),
            None => Value::Null,
        };
        sqlx::query(
            "INSERT INTO user_personalization (tenant_id, user_id, preferences_json) \
             VALUES ($1, $2, jsonb_build_object('defaultImageModel', $3::jsonb)) \
             ON CONFLICT (tenant_id, user_id) DO UPDATE SET \
               preferences_json = jsonb_set( \
                 COALESCE(user_personalization.preferences_json, '{}'::jsonb), \
                 '{defaultImageModel}', $3::jsonb, true), \
               updated_at = now()",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(Jsonb(value))
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(PreferencesResponse {
            default_image_model: default_model,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
