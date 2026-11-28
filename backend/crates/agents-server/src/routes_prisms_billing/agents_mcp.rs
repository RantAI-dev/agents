//! Agent CRUD and authenticated H8-hardened MCP approval verification.

use agents_db::rbac::{AccessLevel, AuthzRequest, OrgUnitStore, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use agents_mcp::verify_approval_binding;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::dto::{
    AgentDto, AgentsPage, ApprovalDto, CreateAgentRequest, CreateApprovalRequest, ListQuery,
    RiskTier, VerifyApprovalRequest, VerifyApprovalResponse,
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

#[utoipa::path(
    post,
    path = "/v1/mcp/approvals",
    tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateApprovalRequest,
    responses(
        (status = 201, description = "Server-stored single-use MCP approval minted", body = ApprovalDto),
        (status = 400, description = "Invalid approval payload"),
        (status = 401, description = "Authentication required")
    )
)]
async fn create_approval(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateApprovalRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let tool_name = body.tool_name.trim();
    if tool_name.is_empty() || body.tool_schema_sha256.trim().is_empty() {
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    }
    let ttl = body.ttl_seconds.unwrap_or(120).clamp(10, 300);
    let expires_at = Utc::now() + chrono::TimeDelta::seconds(ttl);
    let approval_id = Uuid::now_v7();
    let jcs_hash = agents_mcp::sha256_hex(&agents_mcp::canonical_json(&body.args));
    let Ok(version_i32) = i32::try_from(body.resource_version) else {
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    };
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let inserted = sqlx::query(
        "INSERT INTO mcp_approvals \
           (id, tenant_id, actor_user_id, server_id, tool_name, resource_version, \
            tool_schema_sha256, jcs_args_hash, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(approval_id)
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .bind(body.server_id)
    .bind(tool_name)
    .bind(version_i32)
    .bind(body.tool_schema_sha256.trim())
    .bind(&jcs_hash)
    .bind(expires_at)
    .execute(tx.conn())
    .await;
    if inserted.is_err() || tx.commit().await.is_err() {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    (
        StatusCode::CREATED,
        Json(ApprovalDto {
            approval_id,
            server_id: body.server_id,
            tool_name: tool_name.to_owned(),
            resource_version: body.resource_version,
            expires_at_unix: expires_at.timestamp(),
        }),
    )
        .into_response()
}

#[utoipa::path(
    post,
    path = "/v1/mcp/approvals/verify",
    tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = VerifyApprovalRequest,
    responses(
        (status = 200, description = "Server-stored approval verified and consumed single-use", body = VerifyApprovalResponse),
        (status = 403, description = "Approval missing, already consumed, expired, or mismatched"),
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
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    type StoredApprovalRow = (Uuid, String, i32, String, String, DateTime<Utc>);
    // Atomically claim the single-use approval row under FORCE RLS (tenant + actor scoped).
    let stored: Option<StoredApprovalRow> = match sqlx::query_as(
        "UPDATE mcp_approvals SET consumed_at = now() \
         WHERE id = $1 AND consumed_at IS NULL \
         RETURNING server_id, tool_name, resource_version, tool_schema_sha256, jcs_args_hash, expires_at",
    )
    .bind(body.approval_id)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(row) => row,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some((server_id, tool_name, version_i32, schema_sha, args_hash, expires_at)) = stored
    else {
        return ApiError::new(ErrorCode::PermissionDenied).into_response(&req_id);
    };
    let Ok(stored_version) = u32::try_from(version_i32) else {
        let _ = tx.rollback().await;
        return ApiError::new(ErrorCode::PermissionDenied).into_response(&req_id);
    };
    let expected = agents_mcp::ApprovalBinding {
        approval_id: body.approval_id,
        tenant_id: principal.tenant_id,
        actor_id: principal.user_id,
        server_id,
        tool_name,
        resource_version: stored_version,
        tool_schema_sha256: schema_sha,
        jcs_args_hash: args_hash,
        expires_at_unix: expires_at.timestamp(),
    };
    let actual = agents_mcp::ApprovalBinding {
        approval_id: body.approval_id,
        tenant_id: principal.tenant_id,
        actor_id: principal.user_id,
        server_id: body.server_id,
        tool_name: body.tool_name,
        resource_version: body.resource_version,
        tool_schema_sha256: body.tool_schema_sha256,
        jcs_args_hash: agents_mcp::sha256_hex(&agents_mcp::canonical_json(&body.args)),
        expires_at_unix: expires_at.timestamp(),
    };
    if verify_approval_binding(&expected, &actual, Utc::now().timestamp()).is_err() {
        let _ = tx.rollback().await;
        return ApiError::new(ErrorCode::PermissionDenied).into_response(&req_id);
    }
    match tx.commit().await {
        Ok(()) => Json(VerifyApprovalResponse { verified: true }).into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_agents))
        .routes(routes!(create_agent))
        .routes(routes!(get_agent))
        .routes(routes!(create_approval))
        .routes(routes!(verify_approval))
}
