//! Per-agent MCP profiles: which servers an agent may use, its own `skill.md`, its HITL posture, and
//! per-tool overrides.
//!
//! An MCP server is workspace-configured (credentials, admin policy, tenant write floor). An agent
//! profile is the agent author's narrower view of that server: it can only *tighten* the tenant
//! floor, and its `skill.md` is prompt guidance copied from the server on attach, then free to
//! diverge so one agent can be told "read before you write" while another stays terse.
//!
//! `agents.tool_ids` remains the legacy binding and stays readable. When a profile exists for a
//! server, the profile is the authoritative source for that server's tools; legacy ids for servers
//! without a profile keep working unchanged.

use std::collections::BTreeMap;

use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::types::Json as Jsonb;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::shared::{authenticate, authorize, authorize_agent_write, resource_request, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::dto::McpToolDto;
use crate::routes_kb_mcp::mcp_grants::{require_mcp_access, server_viewable, visible_among};
use crate::routes_kb_mcp::mcp_policy::AgentToolPolicyOverride;
use crate::routes_kb_mcp::mcp_servers::tools_for;
use crate::routes_kb_mcp::workspace_features::{WorkspaceFeature, require_member_feature};
use crate::routes_workspace::common::{ApiResult, internal};

/// Upper bound for one profile's `skill.md`. A prompt fragment, not a document store.
pub(crate) const MAX_SKILL_MD_BYTES: usize = 16_384;

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AgentMcpToolOverrideDto {
    #[serde(default)]
    pub enabled: Option<bool>,
    /// `inherit`, `automatic`, `ask`, or `disabled`.
    #[serde(default)]
    pub approval_policy: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AgentMcpProfileDto {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub server_id: Uuid,
    pub server_name: String,
    pub endpoint_url: String,
    pub is_enabled: bool,
    pub skill_md: String,
    /// The server's current built-in guidance, so the editor can offer "reset" without guessing.
    pub default_skill_md: String,
    /// `inherit`, `automatic`, `ask`, or `disabled`.
    pub hitl_policy: String,
    pub tool_overrides: BTreeMap<Uuid, AgentMcpToolOverrideDto>,
    pub tools: Vec<McpToolDto>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AgentMcpProfilesResponse {
    pub data: Vec<AgentMcpProfileDto>,
    /// Servers this agent uses that the caller may not view. They still work in the agent's chats.
    pub hidden_count: i32,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct UpsertAgentMcpProfileRequest {
    #[serde(default)]
    pub is_enabled: Option<bool>,
    #[serde(default)]
    pub skill_md: Option<String>,
    #[serde(default)]
    pub reset_skill_md: Option<bool>,
    #[serde(default)]
    pub hitl_policy: Option<String>,
    #[serde(default)]
    pub tool_overrides: Option<BTreeMap<Uuid, AgentMcpToolOverrideDto>>,
}

fn valid_hitl_policy(value: &str) -> bool {
    AgentToolPolicyOverride::parse(value).is_some()
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct ProfileRow {
    id: Uuid,
    agent_id: Uuid,
    server_id: Uuid,
    is_enabled: bool,
    skill_md: String,
    hitl_policy: String,
    tool_overrides_json: Jsonb<BTreeMap<Uuid, AgentMcpToolOverrideDto>>,
    updated_at: DateTime<Utc>,
    server_name: String,
    endpoint_url: String,
    default_skill_md: String,
}

const PROFILE_SELECT: &str = "SELECT p.id, p.agent_id, p.server_id, p.is_enabled, p.skill_md, \
     p.hitl_policy, p.tool_overrides_json, p.updated_at, s.name AS server_name, \
     s.endpoint_url AS endpoint_url, s.skill_md AS default_skill_md \
     FROM agent_mcp_profiles p \
     JOIN mcp_servers s ON s.tenant_id = p.tenant_id AND s.id = p.server_id";

async fn profiles_for(tx: &mut TenantTx<'_>, agent_id: Uuid) -> Result<Vec<ProfileRow>, ApiError> {
    let sql =
        format!("{PROFILE_SELECT} WHERE p.agent_id = $1 ORDER BY s.name ASC, p.server_id ASC");
    sqlx::query_as(&sql)
        .bind(agent_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())
}

async fn profile_dto(
    tx: &mut TenantTx<'_>,
    row: ProfileRow,
) -> Result<AgentMcpProfileDto, ApiError> {
    let tools = tools_for(tx, row.server_id).await?;
    Ok(AgentMcpProfileDto {
        id: row.id,
        agent_id: row.agent_id,
        server_id: row.server_id,
        server_name: row.server_name,
        endpoint_url: row.endpoint_url,
        is_enabled: row.is_enabled,
        skill_md: row.skill_md,
        default_skill_md: row.default_skill_md,
        hitl_policy: row.hitl_policy,
        tool_overrides: row.tool_overrides_json.0,
        tools,
        updated_at: format_iso_utc(row.updated_at),
    })
}

#[utoipa::path(
    get, path = "/v1/agents/{id}/mcp-profiles", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = AgentMcpProfilesResponse), (status = 401), (status = 404))
)]
async fn list_agent_mcp_profiles(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let req = resource_request(
            principal.user_id,
            "agents",
            "agent",
            id,
            "view",
            AccessLevel::View,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;
        let rows = profiles_for(&mut tx, id).await?;
        let server_ids: Vec<Uuid> = rows.iter().map(|row| row.server_id).collect();
        let visible = visible_among(&mut tx, principal.user_id, &server_ids).await?;
        let total = rows.len();
        let mut data = Vec::with_capacity(total);
        for row in rows {
            if !visible.contains(&row.server_id) {
                continue;
            }
            data.push(profile_dto(&mut tx, row).await?);
        }
        tx.commit().await.map_err(|_| internal())?;
        let hidden_count = i32::try_from(total.saturating_sub(data.len())).unwrap_or(i32::MAX);
        Ok(Json(AgentMcpProfilesResponse { data, hidden_count }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    put, path = "/v1/agents/{id}/mcp-profiles/{server_id}", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("server_id" = Uuid, Path)),
    request_body = UpsertAgentMcpProfileRequest,
    responses(
        (status = 200, body = AgentMcpProfileDto),
        (status = 400), (status = 401), (status = 403), (status = 404)
    )
)]
async fn upsert_agent_mcp_profile(
    State(state): State<AppState>,
    Path((id, server_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpsertAgentMcpProfileRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if let Some(policy) = body.hitl_policy.as_deref()
            && !valid_hitl_policy(policy)
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        if body
            .skill_md
            .as_deref()
            .is_some_and(|skill| skill.len() > MAX_SKILL_MD_BYTES)
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        if body.tool_overrides.as_ref().is_some_and(|overrides| {
            overrides.values().any(|over| {
                over.approval_policy
                    .as_deref()
                    .is_some_and(|policy| !valid_hitl_policy(policy))
            })
        }) {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        if body.reset_skill_md == Some(true) && body.skill_md.is_some() {
            // Ambiguous intent: reset means "discard my edits", so an explicit value contradicts it.
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }

        let mut tx = tenant_tx(&state, &principal).await?;
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Agents).await?;
        authorize_agent_write(&mut tx, principal.user_id, id).await?;
        require_mcp_access(&mut tx, principal.user_id, server_id, AccessLevel::View).await?;
        let server_skill: Option<String> =
            sqlx::query_scalar("SELECT skill_md FROM mcp_servers WHERE id = $1")
                .bind(server_id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
        let server_skill = server_skill.ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        // A key that does not name a tool on that server is dead state: reject it instead of
        // storing an override nothing will ever read.
        if let Some(overrides) = body.tool_overrides.as_ref()
            && !overrides.is_empty()
        {
            let ids: Vec<Uuid> =
                sqlx::query_scalar("SELECT id FROM mcp_tools WHERE server_id = $1")
                    .bind(server_id)
                    .fetch_all(tx.conn())
                    .await
                    .map_err(|_| internal())?;
            if overrides.keys().any(|tool_id| !ids.contains(tool_id)) {
                return Err(ApiError::new(ErrorCode::InvalidRequest));
            }
        }

        lock_binding(&mut tx, id, server_id).await?;
        let reset = body.reset_skill_md == Some(true);
        // Read the current row (locking it) and compute the next state explicitly. An ON CONFLICT
        // ... COALESCE expression would need the same parameter in two type-inference contexts;
        // computing here keeps every column's value unambiguous and keeps partial updates honest.
        type ExistingRow = (
            bool,
            String,
            String,
            Jsonb<BTreeMap<Uuid, AgentMcpToolOverrideDto>>,
        );
        let existing: Option<ExistingRow> = sqlx::query_as(
            "SELECT is_enabled, skill_md, hitl_policy, tool_overrides_json \
             FROM agent_mcp_profiles \
             WHERE tenant_id = $1 AND agent_id = $2 AND server_id = $3 FOR UPDATE",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(server_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let next_enabled = body
            .is_enabled
            .or_else(|| existing.as_ref().map(|row| row.0))
            .unwrap_or(true);
        let next_skill = match (reset, body.skill_md.clone()) {
            (true, _) => server_skill.clone(),
            (false, Some(skill)) => skill,
            (false, None) => existing
                .as_ref()
                .map_or_else(|| server_skill.clone(), |row| row.1.clone()),
        };
        let next_hitl = body
            .hitl_policy
            .clone()
            .or_else(|| existing.as_ref().map(|row| row.2.clone()))
            .unwrap_or_else(|| "inherit".to_owned());
        let next_overrides = body
            .tool_overrides
            .clone()
            .map(Jsonb)
            .or_else(|| existing.map(|row| row.3))
            .unwrap_or_else(|| Jsonb(BTreeMap::new()));
        sqlx::query(
            "INSERT INTO agent_mcp_profiles \
               (id, tenant_id, agent_id, server_id, is_enabled, skill_md, hitl_policy, \
                tool_overrides_json) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT (tenant_id, agent_id, server_id) DO UPDATE SET \
               is_enabled = EXCLUDED.is_enabled, \
               skill_md = EXCLUDED.skill_md, \
               hitl_policy = EXCLUDED.hitl_policy, \
               tool_overrides_json = EXCLUDED.tool_overrides_json, \
               updated_at = now()",
        )
        .bind(Uuid::now_v7())
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(server_id)
        .bind(next_enabled)
        .bind(&next_skill)
        .bind(&next_hitl)
        .bind(&next_overrides)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;

        // The profile is now authoritative for this server, so its tools leave the legacy list.
        detach_legacy_tool_ids(&mut tx, id, server_id).await?;

        let sql = format!("{PROFILE_SELECT} WHERE p.agent_id = $1 AND p.server_id = $2");
        let row: ProfileRow = sqlx::query_as(&sql)
            .bind(id)
            .bind(server_id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
        let dto = profile_dto(&mut tx, row).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/agents/{id}/mcp-profiles/{server_id}", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("server_id" = Uuid, Path)),
    responses((status = 204), (status = 401), (status = 403), (status = 404))
)]
async fn delete_agent_mcp_profile(
    State(state): State<AppState>,
    Path((id, server_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Agents).await?;
        authorize_agent_write(&mut tx, principal.user_id, id).await?;
        // NotFound in every denied case, and before the delete: a caller who cannot see the server
        // must not learn that the agent uses it.
        if !server_viewable(&mut tx, principal.user_id, server_id).await? {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        lock_binding(&mut tx, id, server_id).await?;
        let deleted =
            sqlx::query("DELETE FROM agent_mcp_profiles WHERE agent_id = $1 AND server_id = $2")
                .bind(id)
                .bind(server_id)
                .execute(tx.conn())
                .await
                .map_err(|_| internal())?
                .rows_affected();
        if deleted == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        // A published version may still list this server's tools, and it cannot change. This keeps
        // them off for every version that exists now (`LIVE_TOOL_IDS`).
        sqlx::query(
            "INSERT INTO agent_mcp_detachments (tenant_id, agent_id, server_id, through_version) \
             SELECT $1, $2, $3, COALESCE(max(version), 0) FROM agent_versions WHERE agent_id = $2 \
             ON CONFLICT (tenant_id, agent_id, server_id) DO UPDATE SET \
               through_version = EXCLUDED.through_version, detached_at = now()",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(server_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        detach_legacy_tool_ids(&mut tx, id, server_id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// Every profile write locks the server, then the agent, before it touches the profile. Deleting a
/// server takes the server first and then its profiles, and publishing takes the agent, so any
/// other order can deadlock with one of them or miss a version published meanwhile.
async fn lock_binding(
    tx: &mut TenantTx<'_>,
    agent_id: Uuid,
    server_id: Uuid,
) -> Result<(), ApiError> {
    for (sql, id) in [
        (
            "SELECT id FROM mcp_servers WHERE id = $1 FOR KEY SHARE",
            server_id,
        ),
        ("SELECT id FROM agents WHERE id = $1 FOR UPDATE", agent_id),
    ] {
        let locked: Option<Uuid> = sqlx::query_scalar(sql)
            .bind(id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
        if locked.is_none() {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
    }
    Ok(())
}

/// Removes one server's tool ids from the agent's legacy `tool_ids`, so the profile stays the only
/// authority for that server and the same tool can never be resolved twice in one turn.
async fn detach_legacy_tool_ids(
    tx: &mut TenantTx<'_>,
    agent_id: Uuid,
    server_id: Uuid,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE agents SET \
           tool_ids = ARRAY( \
             SELECT kept.id FROM unnest(tool_ids) AS kept(id) \
             WHERE NOT EXISTS (SELECT 1 FROM mcp_tools t \
                               WHERE t.id = kept.id AND t.server_id = $2)), \
           updated_at = now() \
         WHERE id = $1",
    )
    .bind(agent_id)
    .bind(server_id)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(())
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_agent_mcp_profiles))
        .routes(routes!(upsert_agent_mcp_profile, delete_agent_mcp_profile))
}
