//! Scoped Motion edit proposals: create, read, accept and discard (§6).

use std::collections::{BTreeMap, BTreeSet};

use agents_core::authz::AuthzDecision;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_kernel::{ApiError, ErrorCode, PrismId, UserId, format_iso_utc};
use agents_prism::{ManifestFileEntry, PrismKind, build_manifest};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::dto::PrismVersionDto;
use super::idempotency;
use super::motion_proposal_dto::{
    AcceptMotionProposalRequest, CreateMotionProposalRequest, MotionProposalCreatedDto,
    MotionProposalDto, MotionProposalOutcomeDto, MotionProposalThreadRef,
};
use super::motion_proposal_generate::{RETRY_AFTER_MS, spawn_generation};
use super::prism_save::content_type_for;
use super::prism_save_helpers::motion_max_schema;
use super::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::{ApiResult, internal};
use agents_worker::motion::{
    MAX_INSTRUCTION_CHARS, MAX_PROPOSAL_THREADS, PROPOSAL_TTL_HOURS, ProposalFlags,
    StoredSelectedThread, build_context, build_scope_plan, load_selected_threads, normalize_scope,
    prepare_candidate,
};

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

fn authz_req(user_id: UserId, prism_id: Uuid, action: &str, level: AccessLevel) -> AuthzRequest {
    resource_request(user_id, "prisms", "prism", prism_id, action, level)
}

async fn require_proposal_editor(
    tx: &mut agents_db::TenantTx<'_>,
    user_id: UserId,
    prism_id: Uuid,
) -> Result<(), ApiError> {
    authorize(
        tx,
        &authz_req(user_id, prism_id, "view", AccessLevel::View),
        ErrorCode::NotFound,
    )
    .await?;
    let decision =
        RbacStore::authorize(tx, &authz_req(user_id, prism_id, "edit", AccessLevel::Edit))
            .await
            .map_err(|_| internal())?;
    if matches!(decision, AuthzDecision::Allow) {
        Ok(())
    } else {
        Err(ApiError::new(ErrorCode::PermissionDenied))
    }
}

fn validate_thread_refs(refs: &[MotionProposalThreadRef]) -> Result<(), ApiError> {
    if refs.is_empty() || refs.len() > MAX_PROPOSAL_THREADS {
        return Err(invalid());
    }
    let mut seen = BTreeSet::new();
    for reference in refs {
        if reference.thread_revision <= 0
            || reference.placement_revision <= 0
            || !seen.insert(reference.root_id)
        {
            return Err(invalid());
        }
    }
    Ok(())
}

fn validate_instruction(raw: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(text) = raw.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    if text.chars().count() > MAX_INSTRUCTION_CHARS {
        return Err(invalid());
    }
    Ok(Some(text.to_owned()))
}

fn version_model_or_default(state: &AppState, version_model: Option<&str>) -> Option<String> {
    let usable = version_model
        .map(str::trim)
        .filter(|model| !model.is_empty() && *model != "local-echo")
        .map(ToOwned::to_owned);
    usable.or_else(|| {
        let fallback = state.llm_default_model.trim();
        (!fallback.is_empty() && fallback != "local-echo").then(|| fallback.to_owned())
    })
}

#[derive(Debug, sqlx::FromRow)]
struct ProposalRow {
    id: Uuid,
    base_version: i32,
    state: String,
    scope: String,
    allow_duration_change: bool,
    allow_asset_replacement: bool,
    allow_reparenting: bool,
    selected_threads_json: Value,
    affected_scope_json: Value,
    operations_json: Value,
    outcomes_json: Value,
    candidate_digest: Option<String>,
    candidate_body: Option<String>,
    duration_delta_frames: i32,
    error_code: Option<String>,
    diagnostics_json: Value,
    accepted_version: Option<i32>,
    expires_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

const PROPOSAL_SELECT: &str = "SELECT id, base_version, state, scope, allow_duration_change, \
    allow_asset_replacement, allow_reparenting, selected_threads_json, affected_scope_json, \
    operations_json, outcomes_json, candidate_digest, candidate_body, duration_delta_frames, \
    error_code, diagnostics_json, accepted_version, expires_at, created_at, updated_at \
    FROM prism_motion_proposals";

fn proposal_dto(row: ProposalRow) -> Result<MotionProposalDto, ApiError> {
    let selected: Vec<StoredSelectedThread> =
        serde_json::from_value(row.selected_threads_json).map_err(|_| internal())?;
    let threads = selected
        .into_iter()
        .map(|thread| MotionProposalThreadRef {
            root_id: thread.root_id,
            thread_revision: thread.thread_revision,
            placement_revision: thread.placement_revision,
        })
        .collect();
    let operations: Vec<Value> =
        serde_json::from_value(row.operations_json).map_err(|_| internal())?;
    let outcomes: Vec<MotionProposalOutcomeDto> =
        serde_json::from_value(row.outcomes_json).map_err(|_| internal())?;
    let diagnostics: Vec<String> =
        serde_json::from_value(row.diagnostics_json).map_err(|_| internal())?;
    let retry_after_ms = matches!(row.state.as_str(), "queued" | "generating" | "validating")
        .then_some(RETRY_AFTER_MS);
    Ok(MotionProposalDto {
        id: row.id,
        base_version: row.base_version,
        state: row.state,
        scope: row.scope,
        allow_duration_change: row.allow_duration_change,
        allow_asset_replacement: row.allow_asset_replacement,
        allow_reparenting: row.allow_reparenting,
        duration_delta_frames: row.duration_delta_frames,
        threads,
        operations,
        outcomes,
        affected_scope: row.affected_scope_json,
        candidate_digest: row.candidate_digest,
        candidate_body: row.candidate_body,
        error_code: row.error_code,
        diagnostics,
        accepted_version: row.accepted_version,
        expires_at: format_iso_utc(row.expires_at),
        created_at: format_iso_utc(row.created_at),
        updated_at: format_iso_utc(row.updated_at),
        retry_after_ms,
    })
}

async fn load_proposal(
    conn: &mut sqlx::PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    proposal_id: Uuid,
) -> Result<Option<ProposalRow>, ApiError> {
    let sql = format!("{PROPOSAL_SELECT} WHERE tenant_id = $1 AND prism_id = $2 AND id = $3");
    sqlx::query_as::<_, ProposalRow>(&sql)
        .bind(tenant_id)
        .bind(prism_id)
        .bind(proposal_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|_| internal())
}

async fn expire_if_needed(
    conn: &mut sqlx::PgConnection,
    tenant_id: Uuid,
    row: &mut ProposalRow,
) -> Result<(), ApiError> {
    if row.expires_at > Utc::now() || row.state == "accepted" || row.state == "discarded" {
        return Ok(());
    }
    if row.state == "expired" {
        return Ok(());
    }
    sqlx::query(
        "UPDATE prism_motion_proposals \
         SET state = 'expired', operations_json = '[]'::jsonb, candidate_digest = NULL, \
             candidate_body = NULL, duration_delta_frames = 0, \
             diagnostics_json = '[\"Proposal expired.\"]'::jsonb, updated_at = now() \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id)
    .bind(row.id)
    .execute(conn)
    .await
    .map_err(|_| internal())?;
    row.state = "expired".to_owned();
    row.operations_json = json!([]);
    row.candidate_digest = None;
    row.candidate_body = None;
    row.duration_delta_frames = 0;
    row.diagnostics_json = json!(["Proposal expired."]);
    Ok(())
}

#[utoipa::path(
    post, path = "/v1/prisms/{id}/motion/proposals", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = CreateMotionProposalRequest,
    responses(
        (status = 202, body = MotionProposalCreatedDto),
        (status = 400), (status = 401), (status = 403), (status = 404), (status = 409)
    )
)]
async fn create_motion_proposal(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(req): Json<CreateMotionProposalRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if req.expected_base_version <= 0 {
            return Err(invalid());
        }
        validate_thread_refs(&req.threads)?;
        let scope = normalize_scope(req.scope.as_deref())?;
        let instruction = validate_instruction(req.instruction.as_deref())?;
        let key = idempotency::optional_key(&headers)?
            .ok_or_else(|| ApiError::new(ErrorCode::IdempotencyKeyRequired))?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        require_proposal_editor(&mut tx, principal.user_id, id).await?;
        let payload = serde_json::to_value(&req).map_err(|_| internal())?;
        let scope_key = idempotency::Scope {
            actor: format!("user:{}", principal.user_id.as_uuid()),
            action: "prism.motion.proposal.create",
            resource: format!("prism:{id}"),
            key,
            request_sha256: idempotency::request_hash(&payload)?,
        };
        if let Some(replay) = idempotency::begin(tx.conn(), tenant, &scope_key).await? {
            return Ok(idempotency::replay_response(replay));
        }
        let prism_row: Option<(String, i32)> = sqlx::query_as(
            "SELECT kind, latest_version FROM prisms \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR SHARE",
        )
        .bind(tenant)
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((kind, latest_version)) = prism_row else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if kind != "motion" {
            return Err(invalid());
        }
        if latest_version != req.expected_base_version {
            return Err(ApiError::new(ErrorCode::PrismConflict));
        }
        let base: Option<(String, String, Option<Value>, Option<String>)> = sqlx::query_as(
            "SELECT body_content, content_sha256, design_snapshot_json, model \
             FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(tenant)
        .bind(id)
        .bind(req.expected_base_version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((base_body, _, design_snapshot, version_model)) = base else {
            return Err(ApiError::new(ErrorCode::PrismConflict));
        };
        let base_scene = agents_prism::validate_scene(
            base_body.as_bytes(),
            agents_prism::ValidateOptions {
                max_schema: motion_max_schema(),
            },
        )
        .map_err(|_| internal())?;
        let thread_refs: Vec<(Uuid, i32, i32)> = req
            .threads
            .iter()
            .map(|reference| {
                (
                    reference.root_id,
                    reference.thread_revision,
                    reference.placement_revision,
                )
            })
            .collect();
        let selected = load_selected_threads(
            tx.conn(),
            tenant,
            id,
            req.expected_base_version,
            &base_scene,
            &thread_refs,
        )
        .await?;
        let plan = build_scope_plan(&base_scene, &selected, &scope)?;
        let context = build_context(
            &base_scene,
            req.expected_base_version,
            &selected,
            &plan,
            design_snapshot.as_ref(),
            instruction.as_deref(),
            &scope,
            req.allow_duration_change,
            req.allow_asset_replacement,
            req.allow_reparenting,
        )?;
        let proposal_id = Uuid::now_v7();
        let selected_json = serde_json::to_value(&selected).map_err(|_| internal())?;
        let model = version_model_or_default(&state, version_model.as_deref());
        sqlx::query(
            "INSERT INTO prism_motion_proposals \
               (id, tenant_id, prism_id, base_version, owner_user_id, state, scope, \
                allow_duration_change, allow_asset_replacement, allow_reparenting, \
                instruction, selected_threads_json, context_json, model, expires_at) \
             VALUES ($1, $2, $3, $4, $5, 'queued', $6, $7, $8, $9, $10, $11, $12, $13, \
                     now() + make_interval(hours => $14))",
        )
        .bind(proposal_id)
        .bind(tenant)
        .bind(id)
        .bind(req.expected_base_version)
        .bind(principal.user_id.as_uuid())
        .bind(&scope)
        .bind(req.allow_duration_change)
        .bind(req.allow_asset_replacement)
        .bind(req.allow_reparenting)
        .bind(instruction.as_deref())
        .bind(&selected_json)
        .bind(&context)
        .bind(model.as_deref())
        .bind(i32::try_from(PROPOSAL_TTL_HOURS).unwrap_or(24))
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        for reference in &req.threads {
            sqlx::query(
                "INSERT INTO prism_motion_proposal_roots \
                   (tenant_id, prism_id, proposal_id, root_id, base_version, \
                    thread_revision, placement_revision) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(tenant)
            .bind(id)
            .bind(proposal_id)
            .bind(reference.root_id)
            .bind(req.expected_base_version)
            .bind(reference.thread_revision)
            .bind(reference.placement_revision)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        }
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                ip_addr: None,
                request_id: request_id::current(),
                action: "prism.motion.proposal.created".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                metadata: json!({
                    "proposalId": proposal_id,
                    "baseVersion": req.expected_base_version,
                    "threadCount": req.threads.len(),
                    "scope": scope,
                    "allowDurationChange": req.allow_duration_change,
                    "allowAssetReplacement": req.allow_asset_replacement,
                    "allowReparenting": req.allow_reparenting,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        let created = MotionProposalCreatedDto {
            id: proposal_id,
            state: "queued".to_owned(),
            retry_after_ms: RETRY_AFTER_MS,
        };
        let body_value = serde_json::to_value(&created).map_err(|_| internal())?;
        idempotency::store(tx.conn(), tenant, &scope_key, 202, &body_value).await?;
        tx.commit().await.map_err(|_| internal())?;
        spawn_generation(state.clone(), principal.actor(), id, proposal_id);
        Ok((StatusCode::ACCEPTED, Json(created)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/motion/proposals/{proposalId}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("proposalId" = Uuid, Path)),
    responses(
        (status = 200, body = MotionProposalDto),
        (status = 401), (status = 403), (status = 404)
    )
)]
async fn get_motion_proposal(
    State(state): State<AppState>,
    Path((id, proposal_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        require_proposal_editor(&mut tx, principal.user_id, id).await?;
        let kind: Option<String> = sqlx::query_scalar(
            "SELECT kind FROM prisms WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
        )
        .bind(tenant)
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        match kind.as_deref() {
            None => return Err(ApiError::new(ErrorCode::NotFound)),
            Some("motion") => {}
            Some(_) => return Err(invalid()),
        }
        let Some(mut row) = load_proposal(tx.conn(), tenant, id, proposal_id).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        expire_if_needed(tx.conn(), tenant, &mut row).await?;
        let dto = proposal_dto(row)?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/prisms/{id}/motion/proposals/{proposalId}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("proposalId" = Uuid, Path)),
    responses((status = 204), (status = 401), (status = 403), (status = 404), (status = 409))
)]
async fn delete_motion_proposal(
    State(state): State<AppState>,
    Path((id, proposal_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        require_proposal_editor(&mut tx, principal.user_id, id).await?;
        let state_value: Option<String> = sqlx::query_scalar(
            "SELECT state FROM prism_motion_proposals \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 FOR UPDATE",
        )
        .bind(tenant)
        .bind(id)
        .bind(proposal_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(state_value) = state_value else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if state_value == "accepted" {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("Accepted proposals are history and cannot be deleted."));
        }
        if state_value != "discarded" {
            sqlx::query(
                "UPDATE prism_motion_proposals \
                 SET state = 'discarded', operations_json = '[]'::jsonb, \
                     candidate_digest = NULL, candidate_body = NULL, \
                     duration_delta_frames = 0, updated_at = now() \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
            )
            .bind(tenant)
            .bind(id)
            .bind(proposal_id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            AuditStore::record(
                &mut tx,
                &AuditRecordInput {
                    actor_user_id: Some(principal.user_id),
                    ip_addr: None,
                    request_id: request_id::current(),
                    action: "prism.motion.proposal.discarded".to_owned(),
                    resource_kind: "prism".to_owned(),
                    resource_id: Some(id),
                    outcome: AuditOutcome::Allowed,
                    metadata: json!({ "proposalId": proposal_id }),
                },
            )
            .await
            .map_err(|_| internal())?;
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[derive(Debug, sqlx::FromRow)]
struct AcceptedProposalRow {
    base_version: i32,
    state: String,
    scope: String,
    allow_duration_change: bool,
    allow_asset_replacement: bool,
    allow_reparenting: bool,
    selected_threads_json: Value,
    operations_json: Value,
    outcomes_json: Value,
    candidate_digest: Option<String>,
    candidate_body: Option<String>,
    expires_at: DateTime<Utc>,
    model: Option<String>,
}

fn is_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn strip_derived_fields(value: &Value) -> Value {
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    let mut out = object.clone();
    out.remove("affectedFrames");
    out.remove("rootIds");
    Value::Object(out)
}

#[utoipa::path(
    post, path = "/v1/prisms/{id}/motion/proposals/{proposalId}/accept", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("proposalId" = Uuid, Path)),
    request_body = AcceptMotionProposalRequest,
    responses(
        (status = 201, body = PrismVersionDto),
        (status = 400), (status = 401), (status = 403), (status = 404), (status = 409)
    )
)]
async fn accept_motion_proposal(
    State(state): State<AppState>,
    Path((id, proposal_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(req): Json<AcceptMotionProposalRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if req.expected_base_version <= 0 || !is_digest(&req.candidate_digest) {
            return Err(invalid());
        }
        let mut seen_resolve = BTreeSet::new();
        if req
            .resolve_root_ids
            .iter()
            .any(|root| !seen_resolve.insert(*root))
        {
            return Err(invalid());
        }
        let key = idempotency::optional_key(&headers)?
            .ok_or_else(|| ApiError::new(ErrorCode::IdempotencyKeyRequired))?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        require_proposal_editor(&mut tx, principal.user_id, id).await?;
        let payload = json!({
            "proposalId": proposal_id,
            "expectedBaseVersion": req.expected_base_version,
            "candidateDigest": req.candidate_digest,
            "resolveRootIds": req.resolve_root_ids,
        });
        let scope_key = idempotency::Scope {
            actor: format!("user:{}", principal.user_id.as_uuid()),
            action: "prism.motion.proposal.accept",
            resource: format!("prism:{id}:proposal:{proposal_id}"),
            key,
            request_sha256: idempotency::request_hash(&payload)?,
        };
        if let Some(replay) = idempotency::begin(tx.conn(), tenant, &scope_key).await? {
            return Ok(idempotency::replay_response(replay));
        }
        let prism_row: Option<(String, i32, Option<Uuid>)> = sqlx::query_as(
            "SELECT kind, latest_version, design_system_id FROM prisms \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR NO KEY UPDATE",
        )
        .bind(tenant)
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((kind, latest_version, _design_system_id)) = prism_row else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if kind != "motion" {
            return Err(invalid());
        }
        if latest_version != req.expected_base_version {
            return Err(ApiError::new(ErrorCode::PrismConflict));
        }
        let proposal: Option<AcceptedProposalRow> = sqlx::query_as(
            "SELECT base_version, state, scope, allow_duration_change, allow_asset_replacement, \
                    allow_reparenting, selected_threads_json, operations_json, outcomes_json, \
                    candidate_digest, candidate_body, expires_at, model \
             FROM prism_motion_proposals \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 FOR UPDATE",
        )
        .bind(tenant)
        .bind(id)
        .bind(proposal_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(proposal) = proposal else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if proposal.state == "accepted" {
            return Err(
                ApiError::new(ErrorCode::Conflict).message("This proposal was already accepted.")
            );
        }
        if proposal.expires_at <= Utc::now() {
            let _ = sqlx::query(
                "UPDATE prism_motion_proposals \
                 SET state = 'expired', operations_json = '[]'::jsonb, candidate_digest = NULL, \
                     candidate_body = NULL, duration_delta_frames = 0, \
                     diagnostics_json = '[\"Proposal expired.\"]'::jsonb, updated_at = now() \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
            )
            .bind(tenant)
            .bind(id)
            .bind(proposal_id)
            .execute(tx.conn())
            .await;
            tx.commit().await.map_err(|_| internal())?;
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("This proposal expired. Request a new proposal."));
        }
        if proposal.state != "ready" {
            return Err(
                ApiError::new(ErrorCode::Conflict).message("This proposal is not ready to accept.")
            );
        }
        if proposal.base_version != req.expected_base_version {
            return Err(
                ApiError::new(ErrorCode::Conflict).message("This proposal is for another version.")
            );
        }
        let Some(stored_digest) = proposal.candidate_digest.as_deref() else {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("This proposal has no candidate to accept."));
        };
        if !stored_digest.eq_ignore_ascii_case(&req.candidate_digest) {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("The candidate digest does not match. Refresh the proposal."));
        }
        let Some(stored_body) = proposal.candidate_body.clone() else {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("This proposal has no candidate to accept."));
        };
        let selected: Vec<StoredSelectedThread> =
            serde_json::from_value(proposal.selected_threads_json.clone())
                .map_err(|_| internal())?;
        let mut selected_by_root: BTreeMap<Uuid, &StoredSelectedThread> = BTreeMap::new();
        for thread in &selected {
            selected_by_root.insert(thread.root_id, thread);
        }
        let mut root_ids: Vec<Uuid> = selected.iter().map(|thread| thread.root_id).collect();
        root_ids.sort_unstable();
        let locked_roots: Vec<(Uuid, String, i32)> = sqlx::query_as(
            "SELECT id, status, revision FROM prism_comments \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = ANY($3) AND parent_id IS NULL \
             ORDER BY id ASC FOR UPDATE",
        )
        .bind(tenant)
        .bind(id)
        .bind(root_ids.clone())
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        if locked_roots.len() != selected.len() {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("A selected thread was deleted. Request a new proposal."));
        }
        let mut revisions: BTreeMap<Uuid, i32> = BTreeMap::new();
        for (root_id, status, revision) in locked_roots {
            let Some(expected) = selected_by_root.get(&root_id) else {
                return Err(ApiError::new(ErrorCode::Conflict)
                    .message("A selected thread changed. Request a new proposal."));
            };
            if status != "open" || revision != expected.thread_revision {
                return Err(ApiError::new(ErrorCode::Conflict)
                    .message("A selected thread changed. Request a new proposal."));
            }
            revisions.insert(root_id, revision);
        }
        let placements: Vec<(Uuid, i32, String)> = sqlx::query_as(
            "SELECT root_id, placement_revision, mapping_state FROM prism_comment_placements \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 AND root_id = ANY($4) \
             ORDER BY root_id ASC FOR SHARE",
        )
        .bind(tenant)
        .bind(id)
        .bind(proposal.base_version)
        .bind(root_ids)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        if placements.len() != selected.len() {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("A selected thread placement changed. Request a new proposal."));
        }
        for (root_id, placement_revision, mapping_state) in placements {
            let Some(expected) = selected_by_root.get(&root_id) else {
                return Err(ApiError::new(ErrorCode::Conflict)
                    .message("A selected thread placement changed. Request a new proposal."));
            };
            if placement_revision != expected.placement_revision || mapping_state == "needs_review"
            {
                return Err(ApiError::new(ErrorCode::Conflict)
                    .message("A selected thread placement changed. Request a new proposal."));
            }
        }
        let outcomes: Vec<MotionProposalOutcomeDto> =
            serde_json::from_value(proposal.outcomes_json.clone()).map_err(|_| internal())?;
        let addressed: BTreeSet<Uuid> = outcomes
            .iter()
            .filter(|outcome| outcome.result == "addressed")
            .map(|outcome| outcome.root_id)
            .collect();
        if req
            .resolve_root_ids
            .iter()
            .any(|root| !addressed.contains(root))
        {
            return Err(invalid());
        }
        let base: Option<(String, String, Option<Value>, Option<String>)> = sqlx::query_as(
            "SELECT body_content, content_sha256, design_snapshot_json, entry_file \
             FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(tenant)
        .bind(id)
        .bind(proposal.base_version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((base_body, base_sha, design_snapshot, base_entry)) = base else {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("The proposal base version is no longer available."));
        };
        let base_scene = agents_prism::validate_scene(
            base_body.as_bytes(),
            agents_prism::ValidateOptions {
                max_schema: motion_max_schema(),
            },
        )
        .map_err(|_| internal())?;
        let plan = build_scope_plan(&base_scene, &selected, &proposal.scope)?;
        let raw_ops: Vec<Value> =
            serde_json::from_value(proposal.operations_json.clone()).map_err(|_| internal())?;
        if raw_ops.is_empty() {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("This proposal has no changes to accept."));
        }
        let op_values: Vec<Value> = raw_ops.iter().map(strip_derived_fields).collect();
        agents_worker::motion::check_in_conn(tx.conn(), tenant, &op_values)
            .await
            .map_err(|_| {
                ApiError::new(ErrorCode::Conflict)
                    .message("An approved asset is no longer available. Request a new proposal.")
            })?;
        let flags = ProposalFlags {
            allow_duration_change: proposal.allow_duration_change,
            allow_asset_replacement: proposal.allow_asset_replacement,
            allow_reparenting: proposal.allow_reparenting,
        };
        let candidate = prepare_candidate(
            &base_scene,
            &op_values,
            &plan,
            flags,
            id,
            proposal.base_version,
            &base_sha,
            &selected,
        )
        .map_err(|_| {
            ApiError::new(ErrorCode::Conflict)
                .message("The candidate failed validation. Request a new proposal.")
        })?;
        if !candidate
            .candidate_digest
            .eq_ignore_ascii_case(&req.candidate_digest)
            || candidate.candidate_body != stored_body
        {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("The candidate digest does not match. Refresh the proposal."));
        }
        let Some(new_version) = latest_version.checked_add(1) else {
            return Err(internal());
        };
        let Ok(version_u32) = u32::try_from(new_version) else {
            return Err(invalid());
        };
        let entry_file = base_entry.unwrap_or_else(|| "motion.json".to_owned());
        let manifest = build_manifest(
            PrismId::from_uuid(id),
            principal.tenant_id,
            version_u32,
            PrismKind::Motion,
            entry_file.clone(),
            vec![ManifestFileEntry {
                path: entry_file.clone(),
                content_type: content_type_for(PrismKind::Motion).to_owned(),
                size_bytes: u64::try_from(stored_body.len()).unwrap_or_default(),
                sha256_hex: agents_mcp::jcs::sha256_hex(&stored_body),
            }],
        )
        .map_err(ApiError::from)?;
        let version_id = Uuid::now_v7();
        let created = Utc::now();
        let stored_model = proposal.model.as_deref();
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
                body_content, design_snapshot_json, entry_file, language, created_at, model, \
                saved_by_person, validation_status, validation_diagnostics, \
                validation_checked_at, origin) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, NULL, $10, $11, false, 'ok', \
                     '[]', now(), 'ai')",
        )
        .bind(version_id)
        .bind(tenant)
        .bind(id)
        .bind(new_version)
        .bind(manifest.s3_object_key())
        .bind(&manifest.content_sha256)
        .bind(&stored_body)
        .bind(design_snapshot.as_ref())
        .bind(&entry_file)
        .bind(created)
        .bind(stored_model)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Conflict))?;
        let updated_prism = sqlx::query(
            "UPDATE prisms SET latest_version = $1, updated_at = now() \
             WHERE tenant_id = $2 AND id = $3 AND latest_version < $1",
        )
        .bind(new_version)
        .bind(tenant)
        .bind(id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        if updated_prism.rows_affected() != 1 {
            return Err(ApiError::new(ErrorCode::PrismConflict));
        }
        let updated_proposal = sqlx::query(
            "UPDATE prism_motion_proposals \
             SET state = 'accepted', accepted_version = $4, updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND state = 'ready'",
        )
        .bind(tenant)
        .bind(id)
        .bind(proposal_id)
        .bind(new_version)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        if updated_proposal.rows_affected() != 1 {
            return Err(ApiError::new(ErrorCode::Conflict));
        }
        let mut resolved_ids: Vec<Uuid> = req.resolve_root_ids.clone();
        resolved_ids.sort_unstable();
        for root_id in &resolved_ids {
            let expected_revision = revisions.get(root_id).copied().unwrap_or(0);
            let resolved = sqlx::query(
                "UPDATE prism_comments \
                 SET status = 'resolved', resolved_in_version = $4, resolved_by_user_id = $5, \
                     revision = revision + 1, updated_at = now() \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND parent_id IS NULL \
                   AND status = 'open' AND revision = $6",
            )
            .bind(tenant)
            .bind(id)
            .bind(root_id)
            .bind(new_version)
            .bind(principal.user_id.as_uuid())
            .bind(expected_revision)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            if resolved.rows_affected() != 1 {
                return Err(ApiError::new(ErrorCode::Conflict)
                    .message("A selected thread changed. Request a new proposal."));
            }
        }
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                ip_addr: None,
                request_id: request_id::current(),
                action: "prism.motion.proposal.accepted".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                metadata: json!({
                    "proposalId": proposal_id,
                    "baseVersion": proposal.base_version,
                    "version": new_version,
                    "resolvedRootIds": resolved_ids.iter().map(Uuid::to_string).collect::<Vec<_>>(),
                    "resolvedCount": resolved_ids.len(),
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        let resolved_theme =
            agents_sandbox::ResolvedDesignPalette::from_snapshot(design_snapshot.as_ref())
                .to_var_map();
        let response = PrismVersionDto {
            id: version_id,
            version: new_version,
            manifest_object_key: manifest.s3_object_key(),
            content_sha256: manifest.content_sha256,
            body_content: stored_body,
            created_at: format_iso_utc(created),
            entry_file: Some(entry_file),
            language: None,
            validation_status: "ok".to_owned(),
            validation_diagnostics: Vec::new(),
            repair_status: None,
            resolved_theme,
            model: stored_model.map(ToOwned::to_owned),
        };
        let body_value = serde_json::to_value(&response).map_err(|_| internal())?;
        idempotency::store(tx.conn(), tenant, &scope_key, 201, &body_value).await?;
        tx.commit().await.map_err(|_| internal())?;
        super::prism_motion_post::after_motion_version_saved(&state, tenant, id, new_version).await;
        Ok((StatusCode::CREATED, Json(response)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(crate) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(create_motion_proposal, get_motion_proposal))
        .routes(routes!(delete_motion_proposal))
        .routes(routes!(accept_motion_proposal))
}
