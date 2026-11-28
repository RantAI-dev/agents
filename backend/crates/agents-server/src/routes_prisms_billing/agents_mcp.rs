//! Agent CRUD and authenticated H8-hardened MCP approval verification.

use agents_db::rbac::{AccessLevel, AuthzRequest, OrgUnitStore, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use agents_mcp::verify_approval_binding;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::dto::{
    AgentDto, AgentsPage, ApprovalBindingDto, CreateAgentRequest, ListQuery, RiskTier,
    VerifyApprovalRequest, VerifyApprovalResponse,
};
use super::shared::{authenticate, authorize, tenant_tx};
use crate::AppState;
use crate::http::request_id;

type AgentRow = (
    Uuid,
    String,
    String,
    String,
    String,
    String,
    i32,
    DateTime<Utc>,
);

type AgentDetailRow = (String, String, String, String, String, i32, DateTime<Utc>);

fn agent_dto(row: AgentRow) -> AgentDto {
    AgentDto {
        id: row.0,
        name: row.1,
        description: row.2,
        intended_purpose: row.3,
        risk_tier: row.4,
        system_prompt: row.5,
        version: row.6,
        created_at: format_iso_utc(row.7),
    }
}

#[utoipa::path(
    get,
    path = "/v1/agents",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("cursor" = Option<Uuid>, Query, description = "Keyset cursor (last agent id)"),
        ("limit" = Option<i64>, Query, description = "Page size, capped at 200")
    ),
    responses(
        (status = 200, description = "Agents granted to the caller in this tenant", body = AgentsPage),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_agents(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let units = match OrgUnitStore::user_org_unit_ancestors(&mut tx, principal.user_id).await {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let rows: Vec<AgentRow> = match sqlx::query_as(
        "SELECT a.id, a.name, a.description, a.intended_purpose, a.risk_tier, \
                a.system_prompt, a.version, a.created_at \
         FROM agents a \
         WHERE a.tenant_id = $1 AND a.deleted_at IS NULL \
           AND ($2::uuid IS NULL OR a.id < $2::uuid) \
           AND EXISTS ( \
             SELECT 1 FROM resource_grants g \
             WHERE g.tenant_id = $1 AND g.resource_kind = 'agent' AND g.resource_id = a.id \
               AND ((g.principal_kind = 'user' AND g.principal_id = $3) \
                    OR g.principal_kind = 'tenant' \
                    OR (g.principal_kind = 'org_unit' AND g.principal_id = ANY($4))) \
           ) \
         ORDER BY a.id DESC LIMIT $5",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(query.cursor)
    .bind(principal.user_id.as_uuid())
    .bind(units)
    .bind(limit)
    .fetch_all(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let next_cursor = if i64::try_from(rows.len()).unwrap_or_default() == limit {
        rows.last().map(|row| row.0)
    } else {
        None
    };
    let data = rows.into_iter().map(agent_dto).collect();
    match tx.commit().await {
        Ok(()) => Json(AgentsPage { data, next_cursor }).into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    post,
    path = "/v1/agents",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateAgentRequest,
    responses(
        (status = 200, description = "New tenant agent with an Admin grant for its creator", body = AgentDto),
        (status = 400, description = "Invalid agent metadata"),
        (status = 401, description = "Authentication required")
    )
)]
async fn create_agent(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateAgentRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    if body.name.trim().is_empty() || body.name.chars().count() > 200 {
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    }
    let name = body.name.trim().to_owned();
    let description = body.description.unwrap_or_default();
    let intended_purpose = body.intended_purpose.unwrap_or_default();
    let risk_tier = body.risk_tier.map_or("low", RiskTier::as_str);
    let system_prompt = body.system_prompt.unwrap_or_default();
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let agent_uuid = Uuid::now_v7();
    let created = Utc::now();
    if sqlx::query(
        "INSERT INTO agents \
           (id, tenant_id, owner_user_id, name, description, intended_purpose, risk_tier, \
            system_prompt, version, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 1, $9, $9)",
    )
    .bind(agent_uuid)
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .bind(&name)
    .bind(&description)
    .bind(&intended_purpose)
    .bind(risk_tier)
    .bind(&system_prompt)
    .bind(created)
    .execute(tx.conn())
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    if RbacStore::upsert_resource_grant(
        &mut tx,
        "agent",
        agent_uuid,
        PrincipalKind::User,
        principal.user_id.as_uuid(),
        AccessLevel::Admin,
    )
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    match tx.commit().await {
        Ok(()) => Json(agent_dto((
            agent_uuid,
            name,
            description,
            intended_purpose,
            risk_tier.to_owned(),
            system_prompt,
            1,
            created,
        )))
        .into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    get,
    path = "/v1/agents/{id}",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    responses(
        (status = 200, description = "Granted tenant agent", body = AgentDto),
        (status = 404, description = "Missing, ungranted, or cross-tenant agent"),
        (status = 401, description = "Authentication required")
    )
)]
async fn get_agent(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let row: Option<AgentDetailRow> = match sqlx::query_as(
        "SELECT name, description, intended_purpose, risk_tier, system_prompt, version, \
                    created_at \
             FROM agents WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some((name, description, purpose, tier, prompt, version, created)) = row else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };
    if authorize(
        &mut tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: "agents".to_owned(),
            permission: "agent.view".to_owned(),
            resource_kind: "agent".to_owned(),
            resource_id: id,
            required_level: AccessLevel::View,
            target_org_unit_id: None,
        },
        ErrorCode::NotFound,
    )
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    match tx.commit().await {
        Ok(()) => Json(agent_dto((
            id,
            name,
            description,
            purpose,
            tier,
            prompt,
            version,
            created,
        )))
        .into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

/// Rejects a binding that is not scoped to the authenticated actor and tenant.
fn binding_is_scoped(
    binding: &ApprovalBindingDto,
    principal: &agents_auth::sessions::Principal,
) -> bool {
    binding.tenant_id == principal.tenant_id && binding.actor_id == principal.user_id
}

#[utoipa::path(
    post,
    path = "/v1/mcp/approvals/verify",
    tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = VerifyApprovalRequest,
    responses(
        (status = 200, description = "Approval matches every bound dimension and is unexpired", body = VerifyApprovalResponse),
        (status = 403, description = "Approval mismatch, expiry, or cross-actor replay"),
        (status = 401, description = "Authentication required")
    )
)]
async fn verify_approval(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<VerifyApprovalRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    if !binding_is_scoped(&body.expected, &principal)
        || !binding_is_scoped(&body.actual, &principal)
    {
        return ApiError::new(ErrorCode::PermissionDenied).into_response(&req_id);
    }
    let expected = body.expected.to_binding();
    let actual = body.actual.to_binding();
    match verify_approval_binding(&expected, &actual, Utc::now().timestamp()) {
        Ok(()) => Json(VerifyApprovalResponse { verified: true }).into_response(),
        Err(_) => ApiError::new(ErrorCode::PermissionDenied).into_response(&req_id),
    }
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_agents))
        .routes(routes!(create_agent))
        .routes(routes!(get_agent))
        .routes(routes!(verify_approval))
}
