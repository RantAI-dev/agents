//! Caller profile (`/v1/me`), session management, and tenant usage (Wave 3).
//!
//! The account self-service surface (`security`) and the tenant governance / authoritative billing
//! surface (`governance_billing`) live in sibling modules and are merged into this router, so the
//! composition root (`lib.rs`) only ever sees one vertical.

pub mod governance_billing;
pub mod security;
mod usage_names;

use agents_db::rbac::RbacStore;
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::ApiResult;

const WINDOW_DAYS: i64 = 30;
const MAX_WINDOW_DAYS: i64 = 90;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionSwitchesDto {
    pub authoring: bool,
    pub review: bool,
    pub proposals: bool,
    pub export: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MeProfileDto {
    pub user_id: Uuid,
    pub tenant_id: Uuid,
    pub tenant_name: String,
    pub email: String,
    pub display_name: String,
    pub nickname: String,
    pub work_type: String,
    pub role_slug: String,
    pub is_admin: bool,
    pub plan_tier: String,
    /// `/v1/avatars/{avatarId}` for this workspace, or `null` when none is set.
    #[serde(default)]
    pub avatar_url: Option<String>,
    /// Effective Motion pilot capability switches for this tenant.
    pub motion: MotionSwitchesDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateMeRequest {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default)]
    pub work_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserSessionDto {
    pub id: Uuid,
    pub client_kind: String,
    pub device_label: String,
    pub transport: String,
    pub created_at: String,
    pub updated_at: String,
    pub is_current: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserSessionsResponse {
    pub data: Vec<UserSessionDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RevokeOtherSessionsResponse {
    pub revoked_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelUsageRow {
    /// A house model (`nano`, `swift`, `prime`), `decision`, `safety`, or a catalog model id.
    pub model: String,
    pub requests: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost_micro_usd: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DayUsageRow {
    pub day: String,
    pub requests: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost_micro_usd: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsageSummaryDto {
    pub window_days: i64,
    /// Echoes the effective scope so a caller can tell workspace totals from its own.
    pub scope: String,
    pub total_requests: i64,
    pub total_input_tokens: i64,
    pub total_output_tokens: i64,
    pub total_cost_micro_usd: i64,
    pub by_model: Vec<ModelUsageRow>,
    pub by_day: Vec<DayUsageRow>,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsageQuery {
    /// Window in days, clamped to `1..=90` (default 30).
    #[serde(default)]
    pub days: Option<i64>,
    /// `workspace` (tenant totals) or `me` (caller-only totals). Defaults to `workspace`.
    #[serde(default)]
    pub scope: Option<String>,
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_me))
        .routes(routes!(patch_me))
        .routes(routes!(list_sessions))
        .routes(routes!(revoke_other_sessions))
        .routes(routes!(revoke_session))
        .routes(routes!(usage_summary))
        .routes(routes!(usage_export_csv))
        .merge(security::router())
        .merge(governance_billing::router())
}

type MeRow = (String, String, String, String, String, String, Option<Uuid>);

pub(crate) async fn load_profile(
    tx: &mut agents_db::TenantTx<'_>,
    user_id: agents_kernel::UserId,
    tenant_id: agents_kernel::TenantId,
) -> Result<MeProfileDto, ApiError> {
    let row = sqlx::query_as::<_, MeRow>(
        "SELECT u.email, u.display_name, t.name, tm.role_slug, \
                COALESCE(p.nickname, ''), COALESCE(p.work_type, ''), av.id \
         FROM users u \
         JOIN tenants t ON t.id = $2 \
         JOIN tenant_memberships tm ON tm.user_id = u.id AND tm.tenant_id = $2 \
         LEFT JOIN user_personalization p \
           ON p.user_id = u.id AND p.tenant_id = $2 \
         LEFT JOIN avatar_images av \
           ON av.tenant_id = $2 AND av.user_id = $1 \
         WHERE u.id = $1",
    )
    .bind(user_id.as_uuid())
    .bind(tenant_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?
    .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
    let capabilities = RbacStore::compute_capabilities(tx, user_id)
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let is_admin = matches!(row.3.as_str(), "owner" | "admin")
        || capabilities
            .permissions
            .iter()
            .any(|permission| permission == "audit.read" || permission == "users.manage");
    let switches = crate::routes_prisms_billing::motion_gate::effective_switches(tenant_id);
    Ok(MeProfileDto {
        user_id: user_id.as_uuid(),
        tenant_id: tenant_id.as_uuid(),
        tenant_name: row.2,
        email: row.0,
        display_name: row.1,
        nickname: row.4,
        work_type: row.5,
        role_slug: row.3,
        is_admin,
        // Plan entitlement lives in the hosted billing layer; the OSS database has no plan column.
        plan_tier: "free".to_owned(),
        avatar_url: row.6.map(|avatar_id| format!("/v1/avatars/{avatar_id}")),
        motion: MotionSwitchesDto {
            authoring: switches.authoring,
            review: switches.review,
            proposals: switches.proposals,
            export: switches.export,
        },
    })
}

#[utoipa::path(
    get,
    path = "/v1/me",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Caller profile and effective role", body = MeProfileDto),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Caller profile not found")
    )
)]
async fn get_me(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let profile = load_profile(&mut tx, principal.user_id, principal.tenant_id).await?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(profile).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    patch,
    path = "/v1/me",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = UpdateMeRequest,
    responses(
        (status = 200, description = "Updated caller profile", body = MeProfileDto),
        (status = 400, description = "Invalid display name"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Caller profile not found")
    )
)]
async fn patch_me(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateMeRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let display_name = body.display_name.as_deref().map(str::trim);
        if display_name.is_some_and(|name| name.is_empty() || name.chars().count() > 120)
            || body.nickname.as_deref().is_some_and(|v| v.len() > 120)
            || body.work_type.as_deref().is_some_and(|v| v.len() > 120)
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        if let Some(name) = display_name {
            // SECURITY DEFINER helper from 0010: only the caller's own row can be changed.
            sqlx::query("SELECT update_own_display_name($1)")
                .bind(name)
                .execute(tx.conn())
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        }
        if body.nickname.is_some() || body.work_type.is_some() {
            // Account `workType` and Personalization `displayRole` are one user-facing value; write
            // both so either pane's save is visible in the other without a second round trip.
            sqlx::query(
                "INSERT INTO user_personalization (tenant_id, user_id, nickname, work_type, display_role) \
                 VALUES ($1, $2, COALESCE($3, ''), COALESCE($4, ''), COALESCE($4, '')) \
                 ON CONFLICT (tenant_id, user_id) DO UPDATE SET \
                   nickname = COALESCE($3, user_personalization.nickname), \
                   work_type = COALESCE($4, user_personalization.work_type), \
                   display_role = COALESCE($4, user_personalization.display_role), \
                   updated_at = now()",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(principal.user_id.as_uuid())
            .bind(body.nickname)
            .bind(body.work_type)
            .execute(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        }
        let profile = load_profile(&mut tx, principal.user_id, principal.tenant_id).await?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(profile).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get,
    path = "/v1/me/sessions",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Caller's active sessions", body = UserSessionsResponse),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_sessions(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let rows =
            sqlx::query_as::<_, (Uuid, String, String, String, DateTime<Utc>, DateTime<Utc>)>(
                // A mobile session keeps a renewable refresh token long after its 15-minute access
                // token expired; listing only `access_expires_at > now()` hid every phone session.
                "SELECT id, client_kind, device_label, transport, created_at, updated_at \
             FROM user_sessions \
             WHERE user_id = $1 AND family_revoked_at IS NULL \
               AND GREATEST(access_expires_at, COALESCE(refresh_expires_at, access_expires_at)) > now() \
             ORDER BY created_at DESC, id DESC",
            )
            .bind(principal.user_id.as_uuid())
            .fetch_all(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let current = principal.session_id.as_uuid();
        let data = rows
            .into_iter()
            .map(|row| UserSessionDto {
                id: row.0,
                client_kind: row.1,
                device_label: row.2,
                transport: row.3,
                created_at: format_iso_utc(row.4),
                updated_at: format_iso_utc(row.5),
                is_current: row.0 == current,
            })
            .collect();
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(UserSessionsResponse { data }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete,
    path = "/v1/me/sessions",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "All other session families revoked", body = RevokeOtherSessionsResponse),
        (status = 401, description = "Authentication required")
    )
)]
async fn revoke_other_sessions(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        // The caller's own session stays usable: "sign out everywhere else" must not sign them out.
        let affected = sqlx::query(
            "UPDATE user_sessions SET family_revoked_at = now(), updated_at = now() \
             WHERE tenant_id = $1 AND user_id = $2 AND id <> $3 AND family_revoked_at IS NULL",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(principal.session_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?
        .rows_affected();
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(RevokeOtherSessionsResponse {
            revoked_count: i64::try_from(affected).unwrap_or(i64::MAX),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete,
    path = "/v1/me/sessions/{id}",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Session UUID v7")),
    responses(
        (status = 204, description = "Session family revoked"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Session not found for this user")
    )
)]
async fn revoke_session(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let affected = sqlx::query(
            "UPDATE user_sessions SET family_revoked_at = now(), updated_at = now() \
             WHERE id = $1 AND user_id = $2 AND family_revoked_at IS NULL",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?
        .rows_affected();
        if affected == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

// ---------------------------------------------------------------------------
// Usage Wave 3: one reconciled query feeding both the summary and the CSV export
// ---------------------------------------------------------------------------

struct UsageSlice {
    window_days: i64,
    scope: String,
    totals: (i64, i64, i64, i64),
    by_model: Vec<(String, usage_names::Tally)>,
    by_day: Vec<(String, i64, i64, i64, i64)>,
}

/// Validates the window/scope pair once so the summary and the CSV export can never disagree.
fn usage_window(query: &UsageQuery) -> Result<(i64, Option<String>), ApiError> {
    let days = query.days.unwrap_or(WINDOW_DAYS).clamp(1, MAX_WINDOW_DAYS);
    match query.scope.as_deref().unwrap_or("workspace") {
        "workspace" => Ok((days, None)),
        "me" => Ok((days, Some("me".to_owned()))),
        _ => Err(ApiError::invalid(vec![agents_kernel::FieldError::new(
            "scope",
            "invalid_value",
            "scope must be `workspace` or `me`.",
        )])),
    }
}

async fn load_usage(
    state: &AppState,
    tx: &mut agents_db::TenantTx<'_>,
    principal: &agents_auth::sessions::Principal,
    days: i64,
    scope: &Option<String>,
) -> Result<UsageSlice, ApiError> {
    // `scope == "me"` narrows the very same predicate, so `summary` and `export.csv` always agree.
    let me = scope
        .as_deref()
        .is_some_and(|value| value == "me")
        .then_some(principal.user_id.as_uuid());
    let totals = sqlx::query_as::<_, (i64, i64, i64, i64)>(
        "SELECT COUNT(*), COALESCE(SUM(input_tokens), 0)::bigint, \
                COALESCE(SUM(output_tokens), 0)::bigint, COALESCE(SUM(cost_micro_usd), 0)::bigint \
         FROM usage_events \
         WHERE tenant_id = $1 AND occurred_at > now() - make_interval(days => $2::int) \
           AND ($3::uuid IS NULL OR user_id = $3::uuid)",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(days)
    .bind(me)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let by_model = sqlx::query_as::<_, (String, String, String, i64, i64, i64, i64)>(
        "SELECT catalog_model, provider_family, purpose, COUNT(*), COALESCE(SUM(input_tokens), 0)::bigint, \
                COALESCE(SUM(output_tokens), 0)::bigint, COALESCE(SUM(cost_micro_usd), 0)::bigint \
         FROM usage_events \
         WHERE tenant_id = $1 AND occurred_at > now() - make_interval(days => $2::int) \
           AND ($3::uuid IS NULL OR user_id = $3::uuid) \
         GROUP BY catalog_model, provider_family, purpose",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(days)
    .bind(me)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let by_day = sqlx::query_as::<_, (String, i64, i64, i64, i64)>(
        "SELECT to_char(occurred_at AT TIME ZONE 'UTC', 'YYYY-MM-DD'), COUNT(*), \
                COALESCE(SUM(input_tokens), 0)::bigint, COALESCE(SUM(output_tokens), 0)::bigint, \
                COALESCE(SUM(cost_micro_usd), 0)::bigint \
         FROM usage_events \
         WHERE tenant_id = $1 AND occurred_at > now() - make_interval(days => $2::int) \
           AND ($3::uuid IS NULL OR user_id = $3::uuid) \
         GROUP BY 1 ORDER BY 1",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(days)
    .bind(me)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(UsageSlice {
        window_days: days,
        scope: scope.clone().unwrap_or_else(|| "workspace".to_owned()),
        totals,
        by_model: usage_names::by_name(&usage_names::house_models(state), &by_model),
        by_day,
    })
}

/// Micro-USD to a six-decimal USD string. Never used for money movement, only for display/export.
fn usd(micro: i64) -> String {
    format!("{:.6}", micro as f64 / 1_000_000.0)
}

#[utoipa::path(
    get,
    path = "/v1/usage/summary",
    tag = "billing",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("days" = Option<i64>, Query, description = "Window in days (clamped 1-90, default 30)"),
        ("scope" = Option<String>, Query, description = "`workspace` (tenant) or `me` (caller only)")
    ),
    responses(
        (status = 200, description = "Real tenant or caller usage for the window", body = UsageSummaryDto),
        (status = 400, description = "Invalid scope"),
        (status = 401, description = "Authentication required")
    )
)]
async fn usage_summary(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<UsageQuery>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let (days, scope) = usage_window(&query)?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let slice = load_usage(&state, &mut tx, &principal, days, &scope).await?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(UsageSummaryDto {
            window_days: slice.window_days,
            scope: slice.scope,
            total_requests: slice.totals.0,
            total_input_tokens: slice.totals.1,
            total_output_tokens: slice.totals.2,
            total_cost_micro_usd: slice.totals.3,
            by_model: slice
                .by_model
                .into_iter()
                .map(|(model, tally)| ModelUsageRow {
                    model,
                    requests: tally.0,
                    input_tokens: tally.1,
                    output_tokens: tally.2,
                    cost_micro_usd: tally.3,
                })
                .collect(),
            by_day: slice
                .by_day
                .into_iter()
                .map(|row| DayUsageRow {
                    day: row.0,
                    requests: row.1,
                    input_tokens: row.2,
                    output_tokens: row.3,
                    cost_micro_usd: row.4,
                })
                .collect(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get,
    path = "/v1/usage/export.csv",
    tag = "billing",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("days" = Option<i64>, Query, description = "Window in days (clamped 1-90, default 30)"),
        ("scope" = Option<String>, Query, description = "`workspace` (tenant) or `me` (caller only)")
    ),
    responses(
        (status = 200, description = "Daily usage CSV reconciled with GET /v1/usage/summary"),
        (status = 400, description = "Invalid scope"),
        (status = 401, description = "Authentication required")
    )
)]
async fn usage_export_csv(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<UsageQuery>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let (days, scope) = usage_window(&query)?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let slice = load_usage(&state, &mut tx, &principal, days, &scope).await?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let mut csv = String::from("date,requests,input_tokens,output_tokens,estimated_cost_usd\n");
        for row in &slice.by_day {
            csv.push_str(&format!(
                "{},{},{},{},{}\n",
                row.0,
                row.1,
                row.2,
                row.3,
                usd(row.4)
            ));
        }
        // Summary footer comes from the totals query, not from summing the day rows: the export
        // must reconcile with `GET /v1/usage/summary` by construction.
        csv.push_str(&format!(
            "summary,{},{},{},{}\n",
            slice.totals.0,
            slice.totals.1,
            slice.totals.2,
            usd(slice.totals.3)
        ));
        let filename = format!("usage-{days}d-{}.csv", slice.scope);
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/csv; charset=utf-8")
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            )
            .body(Body::from(csv))
            .map_err(|_| ApiError::new(ErrorCode::Internal))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
