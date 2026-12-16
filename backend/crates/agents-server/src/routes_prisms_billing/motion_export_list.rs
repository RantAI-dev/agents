//! The caller-visible Motion export job list behind a Prism (§7): resumes active jobs and shows
//! recent downloads without the browser having kept job ids.

use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::motion_export_dto::{MotionExportListQuery, MotionExportPage};
use super::motion_exports::{EXPORT_SELECT, ExportRow, row_dto};
use super::prism_comment_support::{page_limit, require_live_prism};
use super::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::{ApiResult, internal};

#[utoipa::path(
    get, path = "/v1/prisms/{id}/exports", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path),
        ("version" = Option<i32>, Query, description = "Only exports of this saved version"),
        ("limit" = Option<i64>, Query, description = "Page size (1-300, default 100)"),
        ("cursor" = Option<Uuid>, Query, description = "Last export id from the previous page")
    ),
    responses(
        (status = 200, description = "Caller-visible export jobs, newest first", body = MotionExportPage),
        (status = 400), (status = 401), (status = 404)
    )
)]
async fn list_motion_exports(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<MotionExportListQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if query.version.is_some_and(|version| version <= 0) {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let limit = page_limit(query.limit)?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &resource_request(
                principal.user_id,
                "prisms",
                "prism",
                id,
                "view",
                AccessLevel::View,
            ),
            ErrorCode::NotFound,
        )
        .await?;
        require_live_prism(tx.conn(), tenant, id).await?;
        let sql = format!(
            "{EXPORT_SELECT} WHERE e.tenant_id = $1 AND e.prism_id = $2 \
             AND ($3::int IS NULL OR e.version = $3) \
             AND ($4::uuid IS NULL OR (e.created_at, e.id) < ( \
               SELECT c.created_at, c.id FROM prism_motion_exports c \
               WHERE c.tenant_id = $1 AND c.prism_id = $2 AND c.id = $4::uuid)) \
             AND EXISTS ( \
               SELECT 1 FROM prism_motion_export_requests r \
               WHERE r.tenant_id = e.tenant_id AND r.prism_id = e.prism_id \
                 AND r.export_id = e.id AND r.requester_user_id = $5 \
                 AND r.cancelled_at IS NULL) \
             ORDER BY e.created_at DESC, e.id DESC LIMIT $6"
        );
        let mut rows: Vec<ExportRow> = sqlx::query_as(&sql)
            .bind(tenant)
            .bind(id)
            .bind(query.version)
            .bind(query.cursor)
            .bind(principal.user_id.as_uuid())
            .bind(limit.saturating_add(1))
            .fetch_all(tx.conn())
            .await
            .map_err(|_| internal())?;
        let has_more = i64::try_from(rows.len()).unwrap_or(0) > limit;
        if has_more {
            rows.truncate(usize::try_from(limit).unwrap_or(0));
        }
        let next_cursor = if has_more {
            rows.last().map(|row| row.id)
        } else {
            None
        };
        let data = rows.iter().map(row_dto).collect();
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(MotionExportPage { data, next_cursor }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(list_motion_exports))
}
