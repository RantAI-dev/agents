//! Tenant-isolated design system CRUD backed directly by `design_systems` under FORCE RLS.

use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::types::Json as Jsonb;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{CreateDesignSystemRequest, DesignSystemDto, DesignSystemsPage};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

type Row = (
    Uuid,
    String,
    Jsonb<Value>,
    String,
    DateTime<Utc>,
    DateTime<Utc>,
);

const COLUMNS: &str = "id, name, tokens_json, design_rules_md, created_at, updated_at";

fn dto(row: Row) -> DesignSystemDto {
    let (id, name, tokens, design_rules_md, created_at, updated_at) = row;
    // Unread token paths are warnings on the response, never a reason to refuse the save.
    let warnings = agents_sandbox::unknown_token_paths(&tokens.0);
    DesignSystemDto {
        id,
        name,
        tokens_json: tokens.0,
        design_rules_md,
        created_at: format_iso_utc(created_at),
        updated_at: format_iso_utc(updated_at),
        warnings,
    }
}

fn valid_name(value: &str) -> bool {
    !value.trim().is_empty() && value.trim().chars().count() <= 200
}

#[utoipa::path(
    get, path = "/v1/design-systems", tag = "design-systems",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses((status = 200, body = DesignSystemsPage), (status = 401))
)]
async fn list_design_systems(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM design_systems ORDER BY created_at DESC, id DESC"
        ))
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(DesignSystemsPage {
            data: rows.into_iter().map(dto).collect(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/design-systems", tag = "design-systems",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateDesignSystemRequest,
    responses(
        (status = 201, body = DesignSystemDto),
        (status = 400, description = "Invalid name or tokens"),
        (status = 401)
    )
)]
async fn create_design_system(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateDesignSystemRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if !valid_name(&body.name)
            || !body.tokens_json.is_object()
            || body
                .design_rules_md
                .as_deref()
                .is_some_and(|rules| rules.chars().count() > 100_000)
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        let row: Row = sqlx::query_as(&format!(
            "INSERT INTO design_systems (id, tenant_id, name, tokens_json, design_rules_md)
             VALUES ($1, $2, $3, $4, $5) RETURNING {COLUMNS}"
        ))
        .bind(Uuid::now_v7())
        .bind(principal.tenant_id.as_uuid())
        .bind(body.name.trim())
        .bind(Jsonb(body.tokens_json))
        .bind(body.design_rules_md.unwrap_or_default())
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::CREATED, Json(dto(row))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/design-systems/{id}", tag = "design-systems",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 401), (status = 404))
)]
async fn delete_design_system(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let deleted = sqlx::query("DELETE FROM design_systems WHERE id = $1")
            .bind(id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        if deleted.rows_affected() == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_design_systems, create_design_system))
        .routes(routes!(delete_design_system))
}
