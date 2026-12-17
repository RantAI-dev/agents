//! Prism title and soft-delete handlers.

use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::dto::{PrismDto, UpdatePrismRequest};
use super::prisms::{CURRENT_VERSION_COLUMNS, CURRENT_VERSION_JOIN};
use super::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::workspace_features::{WorkspaceFeature, require_member_feature};

type UpdatedPrismRow = (
    Uuid,
    String,
    String,
    i32,
    DateTime<Utc>,
    Option<DateTime<Utc>>,
    Option<Uuid>,
    Uuid,
);

#[utoipa::path(
    patch, path = "/v1/prisms/{id}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpdatePrismRequest,
    responses((status = 200, body = PrismDto), (status = 400), (status = 401), (status = 404))
)]
pub(super) async fn update_prism(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<UpdatePrismRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let body = match super::motion_body::parse_json(payload) {
        Ok(value) => value,
        Err(err) => return err.into_response(&request_id::current()),
    };
    let result: Result<_, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let title = body.title.trim();
        if title.is_empty() || title.chars().count() > 200 {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Prisms).await?;
        let req = resource_request(
            principal.user_id,
            "prisms",
            "prism",
            id,
            "edit",
            AccessLevel::Edit,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;
        let row: Option<UpdatedPrismRow> = sqlx::query_as(
            "UPDATE prisms SET title = $3, updated_at = now() \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL \
             RETURNING id, kind, title, latest_version, created_at, updated_at, design_system_id, owner_user_id",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(title)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let Some((pid, kind, saved_title, latest_version, created_at, updated_at, ds_id, owner_uid)) =
            row
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        type ViewRow = (
            Option<i32>,
            Option<String>,
            Option<String>,
            Option<DateTime<Utc>>,
            Option<String>,
        );
        let view_row: Option<ViewRow> =
            sqlx::query_as(&format!(
                "SELECT {CURRENT_VERSION_COLUMNS} FROM prisms p {CURRENT_VERSION_JOIN} \
                 WHERE p.tenant_id = $1 AND p.id = $2",
            ))
            .bind(principal.tenant_id.as_uuid())
            .bind(pid)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let (current_version, v_status, v_diag, v_at, repair_status) =
            view_row.unwrap_or((None, None, None, None, None));
        Ok(Json(PrismDto {
            id: pid,
            kind,
            title: saved_title,
            latest_version,
            published_version: current_version,
            created_at: format_iso_utc(created_at),
            updated_at: updated_at.map(format_iso_utc),
            design_system_id: ds_id,
            owned_by_me: owner_uid == principal.user_id.as_uuid(),
            current_version,
            validation_status: super::prism_validate::effective_status(
                v_status.as_deref(),
                v_at,
                Utc::now(),
            )
            .to_owned(),
            validation_diagnostics: super::prism_validate::parse_diagnostics(v_diag.as_deref()),
            repair_status,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/prisms/{id}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 204, description = "Prism soft-deleted"), (status = 404, description = "Prism not found"))
)]
pub(super) async fn delete_prism(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: Result<_, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Prisms).await?;
        let req = resource_request(principal.user_id, "prisms", "prism", id, "delete", AccessLevel::Admin);
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;
        let updated = sqlx::query("UPDATE prisms SET deleted_at = now(), updated_at = now() WHERE id = $1 AND deleted_at IS NULL")
            .bind(id)
            .execute(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if updated.rows_affected() == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        tx.commit().await.map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }.await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}
