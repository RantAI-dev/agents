//! Workspace routing examples (`docs/design/routing-examples.md`): examples an AI-policy admin
//! adds to an agent's card without editing, publishing or versioning that agent. Stored apart
//! from the agent, merged into the pool cards at read time ([`super::decision_pool::pool_cards`]),
//! and removable at any time. Every admin route needs the AI-policy permission
//! (`can_change_ai_policy`); an agent's own editors may read what was added to theirs.

use agents_core::decision::Candidate;
use agents_db::TenantTx;
use agents_db::ai_policy::TenantAiPolicy;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_kernel::{ApiError, ErrorCode, FieldError, TenantId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::json;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::chat_guard::{compiled_policy, scan_input};
use super::common::{ApiResult, internal};
use super::routing_eval::{RoutingEvalContext, load_context};
use super::routing_examples_dto::{
    AgentRoutingExampleDto, AgentRoutingExamplesPage, CreateRoutingExampleRequest,
    RoutingExampleDto, RoutingExamplesPage,
};
use super::routing_tests_read::resolve_names;
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::ai_policy::can_change_ai_policy;
use crate::routes_kb_mcp::workspace_features::{WorkspaceFeature, require_member_feature};
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

/// Workspace examples one agent may carry (the owner's published card holds at most eight more).
pub(super) const MAX_WORKSPACE_EXAMPLES_PER_AGENT: i64 = 8;
const MAX_EXAMPLE_CHARS: usize = 200;

fn invalid_field(field: &str, code: &'static str, message: &str) -> ApiError {
    ApiError::invalid(vec![FieldError::new(field, code, message)])
}

async fn require_permission(
    tx: &mut TenantTx<'_>,
    user_id: agents_kernel::UserId,
) -> Result<(), ApiError> {
    if can_change_ai_policy(tx, user_id).await? {
        Ok(())
    } else {
        Err(ApiError::new(ErrorCode::PermissionDenied))
    }
}

/// The add/preview text rule before masking: 1–200 characters after trimming, no NUL.
pub(super) fn validate_example_text(raw: &str) -> Result<String, ApiError> {
    if raw.contains('\0') {
        return Err(invalid_field(
            "/text",
            "invalid_format",
            "The text must not contain a NUL character.",
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(invalid_field("/text", "required", "Must not be empty."));
    }
    check_length(trimmed)?;
    Ok(trimmed.to_owned())
}

fn check_length(text: &str) -> Result<(), ApiError> {
    if text.chars().count() > MAX_EXAMPLE_CHARS {
        return Err(invalid_field(
            "/text",
            "too_long",
            "At most 200 characters.",
        ));
    }
    Ok(())
}

/// Masks example text with the tenant's L0 policy before storage, as saved tests are masked.
pub(super) fn mask_example(
    state: &AppState,
    tenant: TenantId,
    policy: &TenantAiPolicy,
    text: &str,
) -> Result<String, ApiError> {
    let compiled = compiled_policy(state, tenant, policy).map_err(|()| internal())?;
    let masked = scan_input(&compiled, text).masked;
    let masked = masked.trim().to_owned();
    if masked.is_empty() {
        return Err(invalid_field("/text", "required", "Must not be empty."));
    }
    // A mask label can be longer than what it hides.
    check_length(&masked)?;
    Ok(masked)
}

/// Serializes example creators per tenant so the 8-example cap and duplicate check cannot race.
pub(super) async fn lock_examples_for_tenant(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
) -> Result<(), ApiError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)")
        .bind(format!("routing_examples:{tenant_id}"))
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
    Ok(())
}

/// The proposal target rule shared by adds and previews: the agent must be in the caller's
/// unfiltered pool and must not be the default agent. Returns its pool card (published examples
/// plus the workspace examples already merged in).
pub(super) fn proposal_card(
    context: &RoutingEvalContext,
    agent_id: Uuid,
) -> Result<&Candidate, ApiError> {
    if agent_id == context.default_agent_id {
        return Err(invalid_field(
            "/agentId",
            "invalid_value",
            "The default agent cannot carry routing examples.",
        ));
    }
    context
        .pool
        .iter()
        .find(|card| card.agent_id.as_uuid() == agent_id)
        .ok_or_else(|| {
            invalid_field(
                "/agentId",
                "invalid_value",
                "Choose an agent you can use for routing.",
            )
        })
}

/// Whether the card already carries this text (owner's published or workspace example).
pub(super) fn card_has_text(card: &Candidate, text: &str) -> bool {
    let key = text.trim().to_lowercase();
    card.examples
        .iter()
        .any(|existing| existing.trim().to_lowercase() == key)
}

fn db_code(error: &sqlx::Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|db| db.code())
        .as_deref()
        .map(str::to_owned)
}

#[derive(sqlx::FromRow)]
struct ExampleRow {
    id: Uuid,
    agent_id: Uuid,
    text: String,
    created_by: Option<Uuid>,
    created_at: DateTime<Utc>,
}

const EXAMPLE_COLUMNS: &str = "id, agent_id, text, created_by, created_at";

fn example_dto(row: ExampleRow, agent_name: Option<String>) -> RoutingExampleDto {
    RoutingExampleDto {
        id: row.id,
        agent_id: row.agent_id,
        agent_name,
        text: row.text,
        created_by: row.created_by,
        created_at: format_iso_utc(row.created_at),
    }
}

async fn record_example_change(
    tx: &mut TenantTx<'_>,
    actor: agents_kernel::UserId,
    action: &str,
    example_id: Uuid,
    agent_id: Uuid,
) -> Result<(), ApiError> {
    AuditStore::record(
        tx,
        &AuditRecordInput {
            actor_user_id: Some(actor),
            action: action.to_owned(),
            resource_kind: "agent".to_owned(),
            resource_id: Some(agent_id),
            outcome: AuditOutcome::Allowed,
            ip_addr: None,
            request_id: request_id::current(),
            metadata: json!({ "exampleId": example_id, "agentId": agent_id }),
        },
    )
    .await
    .map(|_| ())
    .map_err(|_| internal())
}

#[utoipa::path(
    get, path = "/v1/admin/routing/examples", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Workspace routing examples, oldest first", body = RoutingExamplesPage),
        (status = 401),
        (status = 403)
    )
)]
async fn list_routing_examples(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, principal.user_id).await?;
        let rows: Vec<ExampleRow> = sqlx::query_as(&format!(
            "SELECT {EXAMPLE_COLUMNS} FROM routing_examples \
             ORDER BY created_at ASC, id ASC"
        ))
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let agent_ids: Vec<Uuid> = rows.iter().map(|row| row.agent_id).collect();
        let names = resolve_names(&mut tx, &principal, &agent_ids).await?;
        let data: Vec<RoutingExampleDto> = rows
            .into_iter()
            .map(|row| {
                let name = names.get(&row.agent_id).cloned();
                example_dto(row, name)
            })
            .collect();
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(RoutingExamplesPage { data }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/admin/routing/examples", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreateRoutingExampleRequest,
    responses(
        (status = 201, description = "Created routing example", body = RoutingExampleDto),
        (status = 400, description = "Invalid text, duplicate, agent not usable, or the 8-example cap is reached"),
        (status = 401),
        (status = 403)
    )
)]
async fn create_routing_example(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateRoutingExampleRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let trimmed = validate_example_text(&body.text)?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, principal.user_id).await?;
        lock_examples_for_tenant(&mut tx, principal.tenant_id.as_uuid()).await?;
        let context = load_context(&mut tx, &principal).await?;
        let card = proposal_card(&context, body.agent_id)?.clone();
        let masked = mask_example(&state, principal.tenant_id, &context.ai_policy, &trimmed)?;
        if card_has_text(&card, &masked) {
            return Err(invalid_field(
                "/text",
                "duplicate",
                "This agent already has that example.",
            ));
        }
        let count: i64 =
            sqlx::query_scalar("SELECT count(*)::bigint FROM routing_examples WHERE agent_id = $1")
                .bind(body.agent_id)
                .fetch_one(tx.conn())
                .await
                .map_err(|_| internal())?;
        if count >= MAX_WORKSPACE_EXAMPLES_PER_AGENT {
            return Err(invalid_field(
                "/agentId",
                "too_many",
                "At most 8 workspace examples per agent.",
            ));
        }
        let id = Uuid::now_v7();
        let row: ExampleRow = sqlx::query_as(&format!(
            "INSERT INTO routing_examples (id, tenant_id, agent_id, text, created_by) \
             VALUES ($1, $2, $3, $4, $5) RETURNING {EXAMPLE_COLUMNS}"
        ))
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(body.agent_id)
        .bind(&masked)
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|error| match db_code(&error).as_deref() {
            Some("23505") => {
                invalid_field("/text", "duplicate", "This agent already has that example.")
            }
            Some("23503") => invalid_field(
                "/agentId",
                "invalid_value",
                "Choose an agent in this workspace.",
            ),
            _ => internal(),
        })?;
        record_example_change(
            &mut tx,
            principal.user_id,
            "routing_example.added",
            row.id,
            row.agent_id,
        )
        .await?;
        let dto = example_dto(row, context.names.get(&body.agent_id).cloned());
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::CREATED, Json(dto)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/admin/routing/examples/{id}", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Routing example UUID v7")),
    responses(
        (status = 204, description = "Routing example deleted"),
        (status = 401),
        (status = 403),
        (status = 404, description = "Example not found for this caller")
    )
)]
async fn delete_routing_example(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, principal.user_id).await?;
        let agent_id: Option<Uuid> =
            sqlx::query_scalar("DELETE FROM routing_examples WHERE id = $1 RETURNING agent_id")
                .bind(id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
        let Some(agent_id) = agent_id else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        record_example_change(
            &mut tx,
            principal.user_id,
            "routing_example.removed",
            id,
            agent_id,
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// The examples on one agent, for whoever may open its editor, so owners can see what was added.
///
/// The gates are the editor's own, not the AI-policy permission: the workspace's Agents feature, an
/// edit grant, and an agent that still exists, because deleting one keeps its grants.
#[utoipa::path(
    get, path = "/v1/agents/{id}/routing-examples", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    responses(
        (status = 200, description = "Workspace routing examples on this agent, oldest first", body = AgentRoutingExamplesPage),
        (status = 401),
        (status = 404, description = "Agent not found, or the caller may not edit it")
    )
)]
async fn list_agent_routing_examples(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        // Read before the access checks on purpose, as in `pool_cards`: whatever is added after an
        // editor loses access is then either not read, or read and refused below.
        let rows: Vec<ExampleRow> = sqlx::query_as(&format!(
            "SELECT {EXAMPLE_COLUMNS} FROM routing_examples WHERE agent_id = $1 \
             ORDER BY created_at ASC, id ASC"
        ))
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Agents).await?;
        let req = crate::routes_prisms_billing::shared::resource_request(
            principal.user_id,
            "agents",
            "agent",
            id,
            "edit",
            agents_db::rbac::AccessLevel::Edit,
        );
        crate::routes_prisms_billing::shared::authorize(&mut tx, &req, ErrorCode::NotFound).await?;
        let live: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agents WHERE id = $1 AND deleted_at IS NULL)",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        if !live {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let data: Vec<AgentRoutingExampleDto> = rows
            .into_iter()
            .map(|row| AgentRoutingExampleDto {
                id: row.id,
                text: row.text,
                created_at: format_iso_utc(row.created_at),
            })
            .collect();
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(AgentRoutingExamplesPage { data }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_routing_examples, create_routing_example))
        .routes(routes!(delete_routing_example))
        .routes(routes!(list_agent_routing_examples))
}
