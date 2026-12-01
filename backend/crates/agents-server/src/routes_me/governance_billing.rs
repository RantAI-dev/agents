//! Tenant governance policy, consent history, and the authoritative billing read model.
//!
//! Governance rows are tenant-scoped and admin-only to write: a regular member receives `403`
//! rather than a silent no-op, because a member who believes they tightened retention would
//! otherwise be wrong in the most expensive way. Billing reads only what the settlement worker
//! actually recorded — there is no synthesized plan or price here.

use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::RbacStore;
use agents_kernel::{ApiError, ErrorCode, FieldError, UserId, format_iso_utc};
use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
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

const DEFAULT_RETENTION_DAYS: i32 = 365;
const MAX_RETENTION_DAYS: i32 = 3650;
const CONSENT_HISTORY_LIMIT: i64 = 50;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_governance, patch_governance))
        .routes(routes!(consent_history))
        .routes(routes!(get_subscription))
        .routes(routes!(list_invoices))
        .routes(routes!(invoice_receipt))
}

fn internal() -> ApiError {
    ApiError::new(ErrorCode::Internal)
}

fn field_error(field: &str, code: &'static str, message: &str) -> ApiError {
    ApiError::invalid(vec![FieldError::new(field, code, message)])
}

/// Tenant admin gate shared by the governance read (`canManagePolicy`) and write (`403`).
///
/// The membership role is the coarse gate; role permissions (`tenant.admin`, `sso.write`,
/// `users.manage`) additionally cover custom roles that were granted governance authority.
async fn is_tenant_admin(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
    tenant_id: agents_kernel::TenantId,
) -> Result<bool, ApiError> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role_slug FROM tenant_memberships \
         WHERE tenant_id = $1 AND user_id = $2 AND status = 'active'",
    )
    .bind(tenant_id.as_uuid())
    .bind(user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    if matches!(role.as_deref(), Some("owner" | "admin")) {
        return Ok(true);
    }
    let capabilities = RbacStore::compute_capabilities(tx, user_id)
        .await
        .map_err(|_| internal())?;
    Ok(capabilities.permissions.iter().any(|permission| {
        matches!(
            permission.as_str(),
            "tenant.admin" | "sso.write" | "users.manage" | "audit.read"
        )
    }))
}

// ---------------------------------------------------------------------------
// Governance policy
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GovernancePolicyDto {
    pub chat_retention_days: i32,
    pub kb_retention_days: i32,
    pub enforce_mfa: bool,
    pub allow_model_training_opt_in: bool,
    pub monthly_budget_usd: Option<f64>,
    pub updated_at: Option<String>,
    pub can_manage_policy: bool,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateGovernanceRequest {
    #[serde(default)]
    pub chat_retention_days: Option<i32>,
    #[serde(default)]
    pub kb_retention_days: Option<i32>,
    #[serde(default)]
    pub enforce_mfa: Option<bool>,
    #[serde(default)]
    pub allow_model_training_opt_in: Option<bool>,
    /// `None` leaves the budget untouched; an explicit `null` clears it.
    #[serde(default, with = "double_option")]
    pub monthly_budget_usd: Option<Option<f64>>,
}

/// Distinguishes "field absent" from "explicit null" so clearing a budget is expressible.
mod double_option {
    use serde::{Deserialize, Deserializer};

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<Option<f64>>, D::Error>
    where
        D: Deserializer<'de>,
    {
        Option::<f64>::deserialize(deserializer).map(Some)
    }
}

type GovernanceRow = (i32, i32, bool, bool, Option<f64>, DateTime<Utc>);

fn governance_dto(row: Option<GovernanceRow>, can_manage_policy: bool) -> GovernancePolicyDto {
    match row {
        Some((chat, kb, enforce_mfa, training, budget, updated_at)) => GovernancePolicyDto {
            chat_retention_days: chat,
            kb_retention_days: kb,
            enforce_mfa,
            allow_model_training_opt_in: training,
            monthly_budget_usd: budget,
            updated_at: Some(format_iso_utc(updated_at)),
            can_manage_policy,
        },
        // No row yet: the defaults the product behaves as if they were set. `updatedAt` stays null
        // so the UI can distinguish "never configured" from "configured back to the defaults".
        None => GovernancePolicyDto {
            chat_retention_days: DEFAULT_RETENTION_DAYS,
            kb_retention_days: DEFAULT_RETENTION_DAYS,
            enforce_mfa: false,
            allow_model_training_opt_in: false,
            monthly_budget_usd: None,
            updated_at: None,
            can_manage_policy,
        },
    }
}

#[utoipa::path(
    get,
    path = "/v1/me/governance",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Tenant governance policy (defaults when unset)", body = GovernancePolicyDto),
        (status = 401, description = "Authentication required")
    )
)]
async fn get_governance(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let row = sqlx::query_as::<_, GovernanceRow>(
            "SELECT chat_retention_days, kb_retention_days, enforce_mfa, \
                    allow_model_training_opt_in, monthly_budget_usd, updated_at \
             FROM tenant_governance_policies WHERE tenant_id = $1",
        )
        .bind(principal.tenant_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let can_manage = is_tenant_admin(&mut tx, principal.user_id, principal.tenant_id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(governance_dto(row, can_manage)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    patch,
    path = "/v1/me/governance",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = UpdateGovernanceRequest,
    responses(
        (status = 200, description = "Updated tenant governance policy", body = GovernancePolicyDto),
        (status = 400, description = "Retention or budget outside the allowed range"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Tenant admin role required")
    )
)]
async fn patch_governance(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdateGovernanceRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        for (field, value) in [
            ("chatRetentionDays", body.chat_retention_days),
            ("kbRetentionDays", body.kb_retention_days),
        ] {
            if value.is_some_and(|days| !(1..=MAX_RETENTION_DAYS).contains(&days)) {
                return Err(field_error(
                    field,
                    "invalid_value",
                    "Retention must be between 1 and 3650 days.",
                ));
            }
        }
        if body
            .monthly_budget_usd
            .flatten()
            .is_some_and(|budget| !budget.is_finite() || budget < 0.0)
        {
            return Err(field_error(
                "monthlyBudgetUsd",
                "invalid_value",
                "The monthly budget must be a non-negative number of US dollars.",
            ));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        if !is_tenant_admin(&mut tx, principal.user_id, principal.tenant_id).await? {
            tx.rollback().await.map_err(|_| internal())?;
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        // `INSERT … ON CONFLICT` keeps the defaults for fields the request did not name, and the
        // explicit `Option<Option<f64>>` lets an admin clear a budget back to "no cap".
        let row = sqlx::query_as::<_, GovernanceRow>(
            "INSERT INTO tenant_governance_policies \
               (tenant_id, chat_retention_days, kb_retention_days, enforce_mfa, \
                allow_model_training_opt_in, monthly_budget_usd, updated_by) \
             VALUES ($1, COALESCE($2, 365), COALESCE($3, 365), COALESCE($4, false), \
                     COALESCE($5, false), $6, $7) \
             ON CONFLICT (tenant_id) DO UPDATE SET \
               chat_retention_days = COALESCE($2, tenant_governance_policies.chat_retention_days), \
               kb_retention_days = COALESCE($3, tenant_governance_policies.kb_retention_days), \
               enforce_mfa = COALESCE($4, tenant_governance_policies.enforce_mfa), \
               allow_model_training_opt_in = \
                 COALESCE($5, tenant_governance_policies.allow_model_training_opt_in), \
               monthly_budget_usd = CASE WHEN $8 THEN $6 \
                 ELSE tenant_governance_policies.monthly_budget_usd END, \
               updated_by = $7, \
               updated_at = now() \
             RETURNING chat_retention_days, kb_retention_days, enforce_mfa, \
                       allow_model_training_opt_in, monthly_budget_usd, updated_at",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(body.chat_retention_days)
        .bind(body.kb_retention_days)
        .bind(body.enforce_mfa)
        .bind(body.allow_model_training_opt_in)
        .bind(body.monthly_budget_usd.flatten())
        .bind(principal.user_id.as_uuid())
        .bind(body.monthly_budget_usd.is_some())
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "governance.policy.updated".to_owned(),
                resource_kind: "tenant_governance_policy".to_owned(),
                resource_id: Some(principal.tenant_id.as_uuid()),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: req_id.clone(),
                metadata: serde_json::json!({
                    "chatRetentionDays": body.chat_retention_days,
                    "kbRetentionDays": body.kb_retention_days,
                    "enforceMfa": body.enforce_mfa,
                    "allowModelTrainingOptIn": body.allow_model_training_opt_in,
                    "monthlyBudgetUsd": body.monthly_budget_usd.flatten(),
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(governance_dto(Some(row), true)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

// ---------------------------------------------------------------------------
// Consent history
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConsentEventDto {
    pub id: Uuid,
    pub consent_kind: String,
    pub granted: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConsentHistoryResponse {
    pub data: Vec<ConsentEventDto>,
}

#[utoipa::path(
    get,
    path = "/v1/me/consent-history",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Caller's 50 most recent consent changes", body = ConsentHistoryResponse),
        (status = 401, description = "Authentication required")
    )
)]
async fn consent_history(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let rows = sqlx::query_as::<_, (Uuid, String, bool, DateTime<Utc>)>(
            "SELECT id, consent_kind, granted, created_at FROM consent_events \
             WHERE tenant_id = $1 AND user_id = $2 \
             ORDER BY created_at DESC, id DESC LIMIT $3",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(CONSENT_HISTORY_LIMIT)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(ConsentHistoryResponse {
            data: rows
                .into_iter()
                .map(|row| ConsentEventDto {
                    id: row.0,
                    consent_kind: row.1,
                    granted: row.2,
                    created_at: format_iso_utc(row.3),
                })
                .collect(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

// ---------------------------------------------------------------------------
// Authoritative billing read model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubscriptionDto {
    pub plan_tier: String,
    pub status: String,
    pub seat_count: i32,
    pub renews_at: Option<String>,
    /// False when no `billing_subscriptions` row exists for this tenant.
    pub has_subscription: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InvoiceDto {
    pub id: Uuid,
    pub order_id: Option<Uuid>,
    pub invoice_number: String,
    pub description: String,
    pub amount_idr: i64,
    pub status: String,
    pub issued_at: String,
    pub paid_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InvoicesResponse {
    pub data: Vec<InvoiceDto>,
}

#[utoipa::path(
    get,
    path = "/v1/billing/subscription",
    tag = "billing",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Real subscription row, or the honest free default", body = SubscriptionDto),
        (status = 401, description = "Authentication required")
    )
)]
async fn get_subscription(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let row = sqlx::query_as::<_, (String, String, i32, Option<DateTime<Utc>>)>(
            "SELECT plan_tier, status, seat_count, renews_at FROM billing_subscriptions \
             WHERE tenant_id = $1",
        )
        .bind(principal.tenant_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let dto = match row {
            Some((plan_tier, status, seat_count, renews_at)) => SubscriptionDto {
                plan_tier,
                status,
                seat_count,
                renews_at: renews_at.map(format_iso_utc),
                has_subscription: true,
            },
            None => {
                // No subscription was ever recorded. Report the free plan and the real seat count
                // of active members; never invent a paid tier or a price.
                let seats: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM tenant_memberships \
                     WHERE tenant_id = $1 AND status = 'active'",
                )
                .bind(principal.tenant_id.as_uuid())
                .fetch_one(tx.conn())
                .await
                .map_err(|_| internal())?;
                SubscriptionDto {
                    plan_tier: "free".to_owned(),
                    status: "active".to_owned(),
                    seat_count: i32::try_from(seats).unwrap_or(i32::MAX).max(1),
                    renews_at: None,
                    has_subscription: false,
                }
            }
        };
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get,
    path = "/v1/billing/invoices",
    tag = "billing",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Tenant invoices, newest first (empty when none)", body = InvoicesResponse),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_invoices(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                Option<Uuid>,
                String,
                String,
                i64,
                String,
                DateTime<Utc>,
                Option<DateTime<Utc>>,
            ),
        >(
            "SELECT id, order_id, invoice_number, description, amount_idr, status, issued_at, \
                    paid_at \
             FROM billing_invoices WHERE tenant_id = $1 \
             ORDER BY issued_at DESC, id DESC",
        )
        .bind(principal.tenant_id.as_uuid())
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(InvoicesResponse {
            data: rows
                .into_iter()
                .map(|row| InvoiceDto {
                    id: row.0,
                    order_id: row.1,
                    invoice_number: row.2,
                    description: row.3,
                    amount_idr: row.4,
                    status: row.5,
                    issued_at: format_iso_utc(row.6),
                    paid_at: row.7.map(format_iso_utc),
                })
                .collect(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

/// Groups digits with a `.` separator, the Indonesian convention for `amount_idr`.
fn format_idr(amount: i64) -> String {
    let digits = amount.unsigned_abs().to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push('.');
        }
        grouped.push(ch);
    }
    if amount < 0 {
        format!("-{grouped}")
    } else {
        grouped
    }
}

#[utoipa::path(
    get,
    path = "/v1/billing/invoices/{id}/receipt",
    tag = "billing",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Invoice UUID")),
    responses(
        (status = 200, description = "Plain-text receipt for this tenant's invoice"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Invoice not found for this tenant")
    )
)]
async fn invoice_receipt(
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
        let row = sqlx::query_as::<
            _,
            (
                String,
                String,
                i64,
                String,
                DateTime<Utc>,
                Option<DateTime<Utc>>,
                String,
            ),
        >(
            "SELECT i.invoice_number, i.description, i.amount_idr, i.status, i.issued_at, \
                    i.paid_at, t.name \
             FROM billing_invoices i JOIN tenants t ON t.id = i.tenant_id \
             WHERE i.tenant_id = $1 AND i.id = $2",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        // RLS plus the explicit tenant predicate: another tenant's invoice is indistinguishable
        // from a non-existent one.
        let Some((number, description, amount, status, issued_at, paid_at, tenant_name)) = row
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        tx.commit().await.map_err(|_| internal())?;
        let receipt = format!(
            "RANTAI — PAYMENT RECEIPT\n\
             ========================\n\
             Tenant:        {tenant_name}\n\
             Invoice:       {number}\n\
             Description:   {description}\n\
             Amount:        IDR {}\n\
             Status:        {status}\n\
             Issued:        {}\n\
             Paid:          {}\n",
            format_idr(amount),
            format_iso_utc(issued_at),
            paid_at.map_or_else(|| "-".to_owned(), format_iso_utc),
        );
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"receipt-{number}.txt\""),
            )
            .body(Body::from(receipt))
            .map_err(|_| internal())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[cfg(test)]
mod tests {
    use super::format_idr;

    #[test]
    fn idr_amounts_are_grouped_in_thousands() {
        assert_eq!(format_idr(0), "0");
        assert_eq!(format_idr(999), "999");
        assert_eq!(format_idr(1_000), "1.000");
        assert_eq!(format_idr(199_000), "199.000");
        assert_eq!(format_idr(1_234_567), "1.234.567");
        assert_eq!(format_idr(-2_500), "-2.500");
    }
}
