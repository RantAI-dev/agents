//! Scoped Motion edit proposals: create, read, accept and discard (§6).

use std::collections::{BTreeMap, BTreeSet};

use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_kernel::{ApiError, ErrorCode, PrismId, UserId};
use agents_prism::{ManifestFileEntry, PrismKind, build_manifest};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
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
use super::motion_proposal_store::{
    EXPIRABLE_STATES, expire_if_needed, expire_proposal_if_due, load_proposal, proposal_dto,
};
use super::prism_save::content_type_for;
use super::prism_save_helpers::motion_max_schema;
use super::shared::{authenticate, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::{ApiResult, internal};
use agents_worker::motion::{
    MAX_INSTRUCTION_CHARS, MAX_PROPOSAL_THREADS, MotionSwitches, PROPOSAL_TTL_HOURS, ProposalFlags,
    StoredSelectedThread, build_context, build_scope_plan, load_selected_threads, normalize_scope,
    prepare_candidate, promote_verified_proposal, proposal_visual_proof_in_conn,
};

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

pub(super) async fn require_proposal_editor(
    tx: &mut agents_db::TenantTx<'_>,
    user_id: UserId,
    prism_id: Uuid,
) -> Result<(), ApiError> {
    super::shared::require_prism_edit(tx, user_id, prism_id).await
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

pub(super) fn version_model_or_default(
    state: &AppState,
    version_model: Option<&str>,
) -> Option<String> {
    let usable = version_model
        .map(str::trim)
        .filter(|model| !model.is_empty() && *model != "local-echo")
        .map(ToOwned::to_owned);
    usable.or_else(|| {
        let fallback = state.llm_default_model.trim();
        (!fallback.is_empty() && fallback != "local-echo").then(|| fallback.to_owned())
    })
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
    payload: Result<Json<CreateMotionProposalRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let req = match super::motion_body::parse_json(payload) {
        Ok(value) => value,
        Err(err) => return err.into_response(&request_id::current()),
    };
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
        super::motion_gate::require_motion_capability(
            agents_worker::motion::MotionCapability::Proposals,
            principal.tenant_id,
        )?;
        if latest_version != req.expected_base_version {
            return Err(ApiError::new(ErrorCode::PrismConflict)
                .details(json!({ "latestVersion": latest_version })));
        }
        super::motion_admission::require_eligible_version(
            tx.conn(),
            tenant,
            id,
            req.expected_base_version,
        )
        .await?;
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
            return Err(ApiError::new(ErrorCode::PrismConflict)
                .details(json!({ "latestVersion": latest_version })));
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
        expire_if_needed(tx.conn(), tenant, id, proposal_id, &mut row).await?;
        if row.state == "validating"
            && row.candidate_body.is_some()
            && promote_verified_proposal(tx.conn(), tenant, id, proposal_id)
                .await
                .map_err(|_| internal())?
        {
            row = load_proposal(tx.conn(), tenant, id, proposal_id)
                .await?
                .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        }
        let schedule_stills = matches!(row.state.as_str(), "validating" | "ready" | "accepted")
            && row.candidate_body.is_some()
            && MotionSwitches::from_env(tenant).proposals;
        let lineage =
            super::motion_proposal_store::proposal_lineage(tx.conn(), tenant, id, &row).await?;
        let mut dto = proposal_dto(row)?;
        dto.lineage = lineage;
        tx.commit().await.map_err(|_| internal())?;
        if schedule_stills {
            super::prism_motion_post::schedule_proposal_artifacts(
                state.clone(),
                tenant,
                id,
                proposal_id,
            );
        }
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
        let state_value: Option<(String, bool)> = sqlx::query_as(
            "SELECT state, expires_at <= now() FROM prism_motion_proposals \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 FOR UPDATE",
        )
        .bind(tenant)
        .bind(id)
        .bind(proposal_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((state_value, expired_now)) = state_value else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if state_value == "accepted" {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("Accepted proposals are history and cannot be deleted."));
        }
        if expired_now {
            // Expiry is a terminal transition; a discard request never rewrites it.
            let _ = expire_proposal_if_due(tx.conn(), tenant, id, proposal_id).await?;
        } else if state_value == "discarded" {
            // Idempotent.
        } else if matches!(
            state_value.as_str(),
            "queued" | "generating" | "validating" | "ready"
        ) {
            let updated = sqlx::query(&format!(
                "UPDATE prism_motion_proposals \
                 SET state = 'discarded', operations_json = '[]'::jsonb, \
                     candidate_digest = NULL, candidate_body = NULL, \
                     duration_delta_frames = 0, updated_at = now() \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
                   AND accepted_version IS NULL AND expires_at > now() \
                   AND state IN {EXPIRABLE_STATES}"
            ))
            .bind(tenant)
            .bind(id)
            .bind(proposal_id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?
            .rows_affected();
            if updated == 1 {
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
    expired_now: bool,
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
    payload: Result<Json<AcceptMotionProposalRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let req = match super::motion_body::parse_json(payload) {
        Ok(value) => value,
        Err(err) => return err.into_response(&request_id::current()),
    };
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
            super::motion_proposal_store::require_live_proposal_for_replay(
                tx.conn(),
                tenant,
                id,
                proposal_id,
            )
            .await?;
            return Ok(idempotency::replay_response(replay));
        }
        super::motion_gate::require_motion_capability(
            agents_worker::motion::MotionCapability::Proposals,
            principal.tenant_id,
        )?;
        if latest_version != req.expected_base_version {
            return Err(ApiError::new(ErrorCode::PrismConflict)
                .details(json!({ "latestVersion": latest_version })));
        }
        super::motion_admission::require_eligible_version(
            tx.conn(),
            tenant,
            id,
            req.expected_base_version,
        )
        .await?;
        let proposal: Option<AcceptedProposalRow> = sqlx::query_as(
            "SELECT base_version, state, scope, allow_duration_change, allow_asset_replacement, \
                    allow_reparenting, selected_threads_json, operations_json, outcomes_json, \
                    candidate_digest, candidate_body, expires_at <= now() AS expired_now, \
                    model \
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
        if proposal.state == "expired"
            || (proposal.expired_now
                && matches!(
                    proposal.state.as_str(),
                    "queued" | "generating" | "validating" | "ready"
                ))
        {
            let _ = expire_proposal_if_due(tx.conn(), tenant, id, proposal_id).await?;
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
        agents_worker::motion::check_in_conn(
            tx.conn(),
            tenant,
            principal.user_id.as_uuid(),
            &op_values,
        )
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
        let supported: BTreeSet<Uuid> = candidate.affected_root_ids.iter().copied().collect();
        if req
            .resolve_root_ids
            .iter()
            .any(|root| !supported.contains(root))
        {
            return Err(invalid());
        }
        if !proposal_visual_proof_in_conn(
            tx.conn(),
            tenant,
            id,
            proposal_id,
            &candidate.candidate_digest,
            &candidate.candidate_body,
        )
        .await
        .map_err(|_| internal())?
        {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("The preview has not passed its visual check. Refresh the proposal."));
        }
        let admitted_grants = super::motion_admission::admit_existing_motion_prism(
            tx.conn(),
            tenant,
            principal.user_id.as_uuid(),
            id,
            Some(req.expected_base_version),
            &stored_body,
            Some((id, proposal.base_version)),
        )
        .await?
        .file_grants;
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
        let lineage_json = super::motion_admission::motion_lineage_json(
            PrismKind::Motion,
            proposal.base_version,
            new_version,
            &base_body,
            &stored_body,
            &raw_ops,
        );
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
                body_content, design_snapshot_json, entry_file, language, created_at, model, \
                saved_by_person, validation_status, validation_diagnostics, \
                validation_checked_at, origin, lineage_json) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, NULL, $10, $11, false, 'ok', \
                     '[]', now(), 'ai', $12)",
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
        .bind(&lineage_json)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Conflict))?;
        super::motion_version_identity::persist_version_identity(
            tx.conn(),
            true,
            tenant,
            id,
            new_version,
            &manifest.content_sha256,
            design_snapshot.as_ref(),
        )
        .await?;
        agents_worker::motion::store_version_file_grants(
            tx.conn(),
            tenant,
            id,
            new_version,
            &admitted_grants,
        )
        .await
        .map_err(|_| internal())?;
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
            return Err(ApiError::new(ErrorCode::PrismConflict)
                .details(json!({ "latestVersion": latest_version })));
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
        let response = super::motion_version_identity::accepted_version_dto(
            tx.conn(),
            tenant,
            id,
            version_id,
            new_version,
            manifest.s3_object_key(),
            manifest.content_sha256,
            stored_body,
            created,
            entry_file,
            resolved_theme,
            stored_model.map(ToOwned::to_owned),
            lineage_json,
        )
        .await?;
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
        .layer(axum::extract::DefaultBodyLimit::max(
            super::motion_body::MOTION_JSON_BODY_LIMIT,
        ))
}
