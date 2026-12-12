//! Natural-language memory command bar (`POST /v1/memories/command`) and Phase 3 async
//! transactional outbox synthesizer (0ms chat latency, user-only turns, never overwrites
//! `manual` or `pinned` cards, re-checks consent before & after LLM I/O).

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::ai_policy::AiPolicyStore;
use agents_kernel::{ApiError, ErrorCode};
use agents_llm::TokenUsage;
use agents_llm::client::{JsonCallLimits, JsonResponseFormat};
use agents_memory::{
    MemoryAccessContext, MemoryPolicyDecision, MemorySection, MemorySource, TurnInput, TurnRole,
    extractable_user_turns, guard_auto_update, guard_memory_write, slugify_memory_title,
    validate_memory_card,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::chat_guard::{compiled_policy, mask_history_message, scan_input};
use super::chat_replies::{build_llm_request, resolve_model_for_turn};
use super::common::{
    MemoryCommandChangeDto, MemoryCommandRequest, MemoryCommandResponse, MemoryDto, internal,
    memory_scope,
};
use super::memory::{MemoryRow, row_to_dto, user_sensitive_topics_enabled, verify_project_access};
use super::usage::{SideUsage, UsagePurpose, record_side_usage};
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx;

// ---------------------------------------------------------------------------
// Natural-Language Command Bar ("Tell RantAI what to change")
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct PlannedCommand {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    ops: Vec<PlannedOp>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlannedOp {
    action: String,
    #[serde(default)]
    id: Option<Uuid>,
    #[serde(default)]
    section: Option<String>,
    #[serde(default)]
    project_id: Option<Uuid>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    pinned: Option<bool>,
}

/// One completed JSON side call plus everything accounting needs to file it.
struct LlmJsonCall {
    value: Value,
    usage: TokenUsage,
    model: String,
    provider_family: &'static str,
}

async fn run_llm_json(state: &AppState, system: &str, user_prompt: &str) -> Option<LlmJsonCall> {
    let model = resolve_model_for_turn(state, Some("nano"), false);
    let (client, request, provider_family) =
        build_llm_request(state, user_prompt, &model, system, &[], &[], &[], None)?;
    let request = request.with_response_format(JsonResponseFormat::JsonObject);
    // Memory output is long-form, so this side call keeps the streaming budget instead of the
    // decision call's 1.2 s one; only the deadlines differ from a router verdict.
    let completion = client
        .complete_json(
            &request,
            JsonCallLimits::from_deadlines(state.llm_deadlines),
        )
        .await
        .ok()?;
    Some(LlmJsonCall {
        value: completion.value,
        usage: completion.usage,
        model,
        provider_family,
    })
}

/// Files the side call's cost in its own transaction, after the memory writes committed.
///
/// A failed accounting insert must not roll back a plan the model already produced and the user
/// already paid for, so it is logged here rather than returned. Separate is also what keeps a
/// poisoned insert from aborting the memory transaction.
async fn record_memory_usage(
    state: &AppState,
    principal: &Principal,
    call: &LlmJsonCall,
    is_incognito: bool,
) {
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        tracing::warn!("memory usage transaction unavailable");
        return;
    };
    if let Err(error) = record_side_usage(
        &mut tx,
        SideUsage {
            agent_id: None,
            is_incognito,
            provider_family: call.provider_family,
            catalog_model: &call.model,
            purpose: UsagePurpose::Memory,
            cost_micro_usd: 0,
        },
        call.usage,
    )
    .await
    {
        tracing::warn!(error = ?error, "memory usage record failed");
        return;
    }
    if let Err(error) = tx.commit().await {
        tracing::warn!(error = ?error, "memory usage commit failed");
    }
}

/// Deterministic local command planner used when no external LLM key is configured (e.g. CI).
fn fallback_plan_command(
    instruction: &str,
    default_project: Option<Uuid>,
    existing: &[MemoryDto],
) -> PlannedCommand {
    let trimmed = instruction.trim();
    let lower = trimmed.to_ascii_lowercase();
    if let Some(target) = lower
        .strip_prefix("forget ")
        .or_else(|| lower.strip_prefix("delete "))
        .or_else(|| lower.strip_prefix("remove "))
        .or_else(|| lower.strip_prefix("hapus "))
    {
        let needle = target.trim();
        let ops = existing
            .iter()
            .filter(|m| {
                m.title.to_ascii_lowercase().contains(needle)
                    || m.slug.contains(&slugify_memory_title(needle))
            })
            .take(3)
            .map(|m| PlannedOp {
                action: "delete".to_owned(),
                id: Some(m.id),
                section: Some(m.section.as_str().to_owned()),
                project_id: m.project_id,
                title: Some(m.title.clone()),
                summary: None,
                content: None,
                pinned: None,
            })
            .collect::<Vec<_>>();
        return PlannedCommand {
            summary: if ops.is_empty() {
                "No matching memory found to delete.".to_owned()
            } else {
                format!("Deleted {} memory card(s).", ops.len())
            },
            ops,
        };
    }

    let (section, title, content) = if let Some((head, rest)) = trimmed.split_once(':') {
        let head_l = head.trim().to_ascii_lowercase();
        let sec = if default_project.is_some() {
            MemorySection::Projects
        } else if head_l.contains("pref") || head_l.contains("profile") || head_l == "you" {
            MemorySection::You
        } else if head_l.contains("people") || head_l.contains("person") || head_l.contains("team")
        {
            MemorySection::People
        } else if head_l.contains("area") || head_l.contains("engagement") {
            MemorySection::Areas
        } else {
            MemorySection::Topics
        };
        (
            sec,
            head.trim().chars().take(64).collect::<String>(),
            rest.trim().to_owned(),
        )
    } else {
        let sec = if default_project.is_some() {
            MemorySection::Projects
        } else {
            MemorySection::Topics
        };
        let title: String = trimmed.chars().take(48).collect();
        (sec, title, trimmed.to_owned())
    };
    PlannedCommand {
        summary: format!("Updated '{}' in {}.", title, section.as_str()),
        ops: vec![PlannedOp {
            action: "upsert".to_owned(),
            id: None,
            section: Some(section.as_str().to_owned()),
            project_id: default_project,
            title: Some(title),
            summary: None,
            content: Some(content),
            pinned: None,
        }],
    }
}

pub(crate) async fn run_memory_command(
    state: &AppState,
    principal: &Principal,
    body: MemoryCommandRequest,
) -> Result<MemoryCommandResponse, ApiError> {
    let instruction = body.instruction.trim();
    if instruction.is_empty() || instruction.chars().count() > 1200 {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }

    // 1. Short read transaction: load current authorized memories + sensitive-topic preference.
    let (existing, allow_sensitive, ai_policy) = {
        let mut tx = tenant_tx(state, principal).await?;
        if let Some(pid) = body.project_id
            && verify_project_access(&mut tx, principal.user_id, pid)
                .await?
                .is_none()
        {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let allow_sensitive = user_sensitive_topics_enabled(&mut tx, principal.user_id).await?;
        let rows = sqlx::query_as::<_, MemoryRow>(
            "SELECT m.id, m.project_id, p.name AS project_name, m.section, m.slug, m.title, \
                    m.summary, m.source, m.content, m.pinned, m.is_sensitive, \
                    m.source_chat_id, m.created_at, m.updated_at \
             FROM memory_entries m \
             LEFT JOIN projects p ON p.tenant_id = m.tenant_id AND p.id = m.project_id \
               AND p.deleted_at IS NULL \
             WHERE m.user_id = $1 AND m.superseded_at IS NULL \
               AND ($2::uuid IS NULL OR m.project_id = $2::uuid) \
               AND (m.project_id IS NULL OR p.id IS NOT NULL) \
             ORDER BY m.updated_at DESC LIMIT 80",
        )
        .bind(principal.user_id.as_uuid())
        .bind(body.project_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let mut authorized_rows = Vec::with_capacity(rows.len());
        for row in rows {
            if let Some(pid) = row.project_id
                && verify_project_access(&mut tx, principal.user_id, pid)
                    .await?
                    .is_none()
            {
                continue;
            }
            authorized_rows.push(row_to_dto(row));
        }
        let ai_policy = AiPolicyStore::get(&mut tx).await.map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        (authorized_rows, allow_sensitive, ai_policy)
    };
    let rules = compiled_policy(state, principal.tenant_id, &ai_policy).map_err(|()| internal())?;
    let guarded = scan_input(&rules, instruction);
    if guarded.blocked {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }

    // 2. Plan mutations outside DB tx (LLM when configured, deterministic parser otherwise).
    let index_json: Vec<Value> = existing
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "section": m.section,
                "projectId": m.project_id,
                "title": mask_history_message(&rules, "user", &m.title),
                "summary": mask_history_message(&rules, "user", &m.summary),
            })
        })
        .collect();
    let sys_prompt = agents_prompts::prompt(agents_prompts::PromptId::MemoryOrganise).text;
    let user_prompt = json!({
        "instruction": guarded.masked,
        "scopedProjectId": body.project_id,
        "existingMemories": index_json,
    })
    .to_string();

    let planned_call = run_llm_json(state, sys_prompt, &user_prompt).await;
    let planned = match &planned_call {
        Some(call) => serde_json::from_value::<PlannedCommand>(call.value.clone())
            .unwrap_or_else(|_| fallback_plan_command(instruction, body.project_id, &existing)),
        None => fallback_plan_command(instruction, body.project_id, &existing),
    };

    // 3. Apply validated mutations atomically in a single TenantTx.
    let mut tx = tenant_tx(state, principal).await?;
    let mut changes = Vec::new();
    for op in planned.ops.into_iter().take(6) {
        match op.action.trim().to_ascii_lowercase().as_str() {
            "delete" => {
                let target_id = op.id.or_else(|| {
                    let needle = op.title.as_deref().map(slugify_memory_title)?;
                    existing.iter().find(|m| m.slug == needle).map(|m| m.id)
                });
                let Some(id) = target_id else { continue };
                let deleted: Option<(String, String)> = sqlx::query_as(
                    "DELETE FROM memory_entries \
                     WHERE id = $1 AND user_id = $2 \
                       AND ($3::uuid IS NULL OR project_id = $3::uuid) \
                     RETURNING section, title",
                )
                .bind(id)
                .bind(principal.user_id.as_uuid())
                .bind(body.project_id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
                if let Some((sec, title)) = deleted {
                    changes.push(MemoryCommandChangeDto {
                        action: "deleted".to_owned(),
                        id,
                        section: MemorySection::parse(&sec).unwrap_or(MemorySection::Topics),
                        title,
                        memory: None,
                    });
                }
            }
            "upsert" | "create" | "update" => {
                let target_project = body.project_id.or(op.project_id);
                let project_name = match target_project {
                    Some(pid) => {
                        match verify_project_access(&mut tx, principal.user_id, pid).await? {
                            Some(name) => Some(name),
                            None => continue,
                        }
                    }
                    None => None,
                };
                let section = match (
                    target_project,
                    op.section.as_deref().and_then(MemorySection::parse),
                ) {
                    (Some(_), _) => MemorySection::Projects,
                    (None, Some(MemorySection::Projects) | None) => MemorySection::Topics,
                    (None, Some(sec)) => sec,
                };
                let content = op.content.as_deref().unwrap_or(instruction);
                let Ok(validated) = validate_memory_card(
                    section,
                    op.title.as_deref().unwrap_or(""),
                    op.summary.as_deref().unwrap_or(""),
                    content,
                    MemorySource::Manual,
                    allow_sensitive,
                ) else {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                };
                let scope = memory_scope(target_project);
                let ctx = MemoryAccessContext::new(scope, false);
                guard_memory_write(&scope, &ctx).map_err(|_| internal())?;

                let id = Uuid::now_v7();
                let existed = existing.iter().any(|m| {
                    m.project_id == target_project
                        && m.section == validated.section
                        && m.slug == validated.slug
                });
                let row = sqlx::query_as::<_, MemoryRow>(
                    "INSERT INTO memory_entries \
                       (id, tenant_id, user_id, project_id, section, slug, title, summary, source, \
                        content, pinned, is_sensitive, valid_from, updated_at) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'manual', $9, $10, $11, now(), now()) \
                     ON CONFLICT (tenant_id, user_id, \
                       COALESCE(project_id, '00000000-0000-0000-0000-000000000000'::uuid), section, slug) \
                     WHERE superseded_at IS NULL AND slug <> '' \
                     DO UPDATE SET \
                       title = EXCLUDED.title, summary = EXCLUDED.summary, \
                       content = EXCLUDED.content, source = 'manual', \
                       pinned = COALESCE($12, memory_entries.pinned), \
                       is_sensitive = EXCLUDED.is_sensitive, updated_at = now() \
                     RETURNING id, project_id, NULL::text AS project_name, section, slug, title, summary, \
                               source, content, pinned, is_sensitive, source_chat_id, created_at, updated_at",
                )
                .bind(id)
                .bind(principal.tenant_id.as_uuid())
                .bind(principal.user_id.as_uuid())
                .bind(target_project)
                .bind(validated.section.as_str())
                .bind(&validated.slug)
                .bind(&validated.title)
                .bind(&validated.summary)
                .bind(&validated.content)
                .bind(op.pinned.unwrap_or(validated.section == MemorySection::You))
                .bind(validated.is_sensitive)
                .bind(op.pinned)
                .fetch_one(tx.conn())
                .await
                .map_err(|_| internal())?;
                let mut dto = row_to_dto(row);
                dto.project_name = project_name;
                changes.push(MemoryCommandChangeDto {
                    action: if existed { "updated" } else { "created" }.to_owned(),
                    id: dto.id,
                    section: dto.section,
                    title: dto.title.clone(),
                    memory: Some(dto),
                });
            }
            _ => {}
        }
    }
    tx.commit().await.map_err(|_| internal())?;
    if let Some(call) = &planned_call {
        // The command bar has no session, so it can never be incognito.
        record_memory_usage(state, principal, call, false).await;
    }

    let summary = if planned.summary.trim().is_empty() {
        format!("Applied {} memory change(s).", changes.len())
    } else {
        planned.summary
    };
    Ok(MemoryCommandResponse { summary, changes })
}

// ---------------------------------------------------------------------------
// Phase 3: Session Summary Indexing & Transactional Outbox Auto-Synthesis
// ---------------------------------------------------------------------------

/// SQL condition on `chat_sessions s`: may past-chat search use this chat's title?
///
/// The client names a new chat after a question it has yet to send, and that question may never
/// arrive, or be refused or stopped. So a title counts only when the person renamed the chat, or when
/// a question that may be remembered says the same: its text, or the name of a file sent with it.
/// Clients shorten a long title and end it with an ellipsis.
pub(super) const TITLE_FINDABLE: &str = "(s.renamed_at IS NOT NULL OR EXISTS ( \
     SELECT 1 FROM chat_messages f \
     WHERE f.session_id = s.id AND f.role = 'user' AND f.status = 'active' \
       AND NOT f.exclude_from_memory \
       AND (strpos(f.content #>> '{}'::text[], rtrim(s.title, '…')) > 0 \
            OR EXISTS (SELECT 1 FROM jsonb_array_elements(f.attachments) a \
                       WHERE strpos(a ->> 'filename', rtrim(s.title, '…')) > 0))))";

/// Updates `chat_sessions.summary_text` and `summary_tsv` inside the persist transaction for
/// non-incognito sessions so `search_past_chats` works immediately.
///
/// A turn excluded from memory only moves the chat up in Recents: its text stays out of the index.
pub(crate) async fn update_session_summary_index(
    tx: &mut TenantTx<'_>,
    session_id: Uuid,
    is_incognito: bool,
    exclude_from_memory: bool,
    user_text: &str,
) -> Result<(), sqlx::Error> {
    if is_incognito {
        return Ok(());
    }
    let snippet: String = user_text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(360)
        .collect();
    if exclude_from_memory || snippet.is_empty() {
        sqlx::query(
            "UPDATE chat_sessions SET updated_at = now() WHERE id = $1 AND NOT is_incognito",
        )
        .bind(session_id)
        .execute(tx.conn())
        .await?;
        return Ok(());
    }
    sqlx::query(&format!(
        "UPDATE chat_sessions s \
         SET summary_text = next.summary, \
             summary_tsv = to_tsvector('simple', \
               CASE WHEN {TITLE_FINDABLE} THEN s.title ELSE '' END || ' ' || next.summary), \
             updated_at = now() \
         FROM (SELECT left(CASE WHEN COALESCE(summary_text, '') = '' THEN $2 \
                                ELSE summary_text || ' | ' || $2 END, 1800) AS summary \
               FROM chat_sessions WHERE id = $1) next \
         WHERE s.id = $1 AND NOT s.is_incognito"
    ))
    .bind(session_id)
    .bind(&snippet)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Enqueues an idempotent outbox job inside the chat persist transaction when learning is enabled.
pub(crate) async fn enqueue_memory_extraction(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    session_id: Uuid,
    project_id: Option<Uuid>,
    message_id: Uuid,
    policy: MemoryPolicyDecision,
) -> Result<Option<Uuid>, sqlx::Error> {
    if !policy.enqueue_extraction {
        return Ok(None);
    }
    let job_id = Uuid::now_v7();
    let inserted = sqlx::query(
        "INSERT INTO memory_extraction_jobs \
           (id, tenant_id, user_id, session_id, project_id, message_id, status) \
         VALUES ($1, $2, $3, $4, $5, $6, 'pending') \
         ON CONFLICT (tenant_id, message_id) DO NOTHING",
    )
    .bind(job_id)
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .bind(session_id)
    .bind(project_id)
    .bind(message_id)
    .execute(tx.conn())
    .await?
    .rows_affected();
    Ok((inserted > 0).then_some(job_id))
}

/// Returns true when the server should spawn inline background memory synthesis for this turn.
/// Skips trivial short turns (< 24 chars) to avoid burning LLM spend on "ok"/"thanks", and skips
/// loopback test stubs unless `RANTAI_MEMORY_AUTO_SYNTHESIS=true` is explicitly opted in.
#[must_use]
pub(crate) fn should_spawn_memory_synthesis(state: &AppState, user_text: &str) -> bool {
    if user_text.trim().chars().count() < 24 {
        return false;
    }
    let Some(base_url) = state.llm_base_url.as_deref() else {
        return false;
    };
    let lower = base_url.to_ascii_lowercase();
    let is_loopback = lower.contains("://127.0.0.1")
        || lower.contains("://localhost")
        || lower.contains("://[::1]");
    if is_loopback {
        return matches!(
            std::env::var("RANTAI_MEMORY_AUTO_SYNTHESIS")
                .ok()
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("1" | "true" | "yes" | "on")
        );
    }
    true
}

/// Closes an unfinished job that has nothing a model may read.
async fn skip_extraction_job(state: &AppState, principal: &Principal, job_id: Uuid) {
    if let Ok(mut tx) = tenant_tx(state, principal).await {
        let _ = sqlx::query(
            "UPDATE memory_extraction_jobs SET status = 'skipped', processed_at = now() \
             WHERE id = $1 AND status IN ('pending', 'processing')",
        )
        .bind(job_id)
        .execute(tx.conn())
        .await;
        let _ = tx.commit().await;
    }
}

/// Processes a single outbox job asynchronously with ZERO chat-turn latency:
/// - Re-checks live user consent (`memory_enabled && !memory_paused`), non-incognito/non-deleted
///   session, and live project access BEFORE calling the LLM and AGAIN BEFORE committing.
/// - Reads ONLY `role = 'user' AND exclude_from_memory = false` turns via `extractable_user_turns`.
/// - Strictly refuses to overwrite `manual` or `pinned` cards (`guard_auto_update`).
pub(crate) async fn process_memory_extraction_job(
    state: AppState,
    principal: Principal,
    job_id: Uuid,
) {
    if state.llm_base_url.is_none() {
        // Without a configured LLM, leave the job cleanly marked skipped so tests stay deterministic.
        skip_extraction_job(&state, &principal, job_id).await;
        return;
    }

    // 1. Claim job + load ONLY eligible user-authored turns + current consent inside short tx.
    let claimed = async {
        let mut tx = tenant_tx(&state, &principal).await.ok()?;
        let row: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
            "UPDATE memory_extraction_jobs SET status = 'processing', attempts = attempts + 1 \
             WHERE id = $1 AND user_id = $2 AND status = 'pending' \
             RETURNING session_id, project_id",
        )
        .bind(job_id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .ok()?;
        let (session_id, project_id) = row?;

        let pref: Option<(bool, bool, bool)> = sqlx::query_as(
            "SELECT memory_enabled, memory_paused, sensitive_topics_enabled \
             FROM user_personalization WHERE user_id = $1",
        )
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .ok()?;
        let (mem_enabled, mem_paused, allow_sensitive) = pref.unwrap_or((true, false, false));
        let session: Option<(bool, bool)> = sqlx::query_as(
            "SELECT is_incognito, deleted_at IS NULL FROM chat_sessions WHERE id = $1",
        )
        .bind(session_id)
        .fetch_optional(tx.conn())
        .await
        .ok()?;
        let (is_incognito, is_live) = session.unwrap_or((false, false));
        let project_ok = match project_id {
            Some(pid) => verify_project_access(&mut tx, principal.user_id, pid)
                .await
                .ok()
                .flatten()
                .is_some(),
            None => true,
        };
        if !mem_enabled || mem_paused || is_incognito || !is_live || !project_ok {
            let _ = sqlx::query(
                "UPDATE memory_extraction_jobs SET status = 'skipped', processed_at = now() WHERE id = $1",
            )
            .bind(job_id)
            .execute(tx.conn())
            .await;
            let _ = tx.commit().await;
            return None;
        }

        let user_msgs: Vec<String> = sqlx::query_scalar(
            "SELECT content #>> '{}'::text[] FROM chat_messages \
             WHERE session_id = $1 AND role = 'user' AND status = 'active' \
               AND NOT exclude_from_memory \
             ORDER BY seq DESC LIMIT 6",
        )
        .bind(session_id)
        .fetch_all(tx.conn())
        .await
        .unwrap_or_default();
        let existing: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT section, slug, title, summary FROM memory_entries \
             WHERE user_id = $1 AND superseded_at IS NULL \
               AND (($2::uuid IS NULL AND project_id IS NULL) OR project_id = $2::uuid) \
             ORDER BY updated_at DESC LIMIT 40",
        )
        .bind(principal.user_id.as_uuid())
        .bind(project_id)
        .fetch_all(tx.conn())
        .await
        .unwrap_or_default();
        let ai_policy = AiPolicyStore::get(&mut tx).await.ok()?;
        let rules = compiled_policy(&state, principal.tenant_id, &ai_policy).ok()?;
        tx.commit().await.ok()?;
        Some((
            session_id,
            project_id,
            allow_sensitive,
            user_msgs,
            existing,
            rules,
        ))
    }
    .await;

    let Some((session_id, project_id, allow_sensitive, user_msgs, existing, rules)) = claimed
    else {
        return;
    };

    // The rows hold what the user typed, and the rules may be stricter now than when it was sent.
    let turn_inputs: Vec<TurnInput> = user_msgs
        .into_iter()
        .rev()
        .map(|text| scan_input(&rules, &text))
        .filter(|guarded| !guarded.blocked)
        .map(|guarded| TurnInput::new(TurnRole::User, guarded.masked))
        .collect();
    let extractable = extractable_user_turns(&turn_inputs);
    if extractable.is_empty() {
        skip_extraction_job(&state, &principal, job_id).await;
        return;
    }

    // 2. Tool-free TokenHub synthesis call strictly outside DB tx.
    let sys_prompt = agents_prompts::prompt(agents_prompts::PromptId::MemoryExtract).text;
    let existing_json: Vec<Value> = existing
        .iter()
        .map(|(sec, slug, title, sum)| {
            let masked = |text: &str| mask_history_message(&rules, "user", text);
            json!({
                "section": sec,
                "slug": masked(slug),
                "title": masked(title),
                "summary": masked(sum),
            })
        })
        .collect();
    let prompt = json!({
        "userStatements": extractable,
        "scopedProjectId": project_id,
        "existingCards": existing_json,
    })
    .to_string();

    let planned_call = run_llm_json(&state, sys_prompt, &prompt).await;
    let planned = planned_call
        .as_ref()
        .and_then(|call| serde_json::from_value::<PlannedCommand>(call.value.clone()).ok());

    // 3. Re-check consent & commit validated auto-updates (never overwriting manual or pinned cards).
    let Ok(mut tx) = tenant_tx(&state, &principal).await else {
        return;
    };
    let still_allowed: bool = sqlx::query_scalar(
        "SELECT COALESCE((SELECT memory_enabled AND NOT memory_paused FROM user_personalization WHERE user_id = $1), true)",
    )
    .bind(principal.user_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .unwrap_or(false);
    let project_still_allowed = match project_id {
        Some(pid) => verify_project_access(&mut tx, principal.user_id, pid)
            .await
            .ok()
            .flatten()
            .is_some(),
        None => true,
    };

    if still_allowed
        && project_still_allowed
        && let Some(plan) = planned
    {
        for op in plan.ops.into_iter().take(3) {
            if !op.action.eq_ignore_ascii_case("upsert") {
                continue;
            }
            let section = match (
                project_id,
                op.section.as_deref().and_then(MemorySection::parse),
            ) {
                (Some(_), _) => MemorySection::Projects,
                (None, Some(MemorySection::Projects) | None) => MemorySection::Topics,
                (None, Some(sec)) => sec,
            };
            let Some(content) = op.content.as_deref() else {
                continue;
            };
            let Ok(validated) = validate_memory_card(
                section,
                op.title.as_deref().unwrap_or(""),
                op.summary.as_deref().unwrap_or(""),
                content,
                MemorySource::Auto,
                allow_sensitive,
            ) else {
                continue;
            };
            // Check existing card's source & pinned status so auto-extraction NEVER overwrites manual/pinned.
            let existing_meta: Option<(String, bool)> = sqlx::query_as(
                "SELECT source, pinned FROM memory_entries \
                 WHERE user_id = $1 AND superseded_at IS NULL \
                   AND (($2::uuid IS NULL AND project_id IS NULL) OR project_id = $2::uuid) \
                   AND section = $3 AND slug = $4",
            )
            .bind(principal.user_id.as_uuid())
            .bind(project_id)
            .bind(validated.section.as_str())
            .bind(&validated.slug)
            .fetch_optional(tx.conn())
            .await
            .ok()
            .flatten();
            if let Some((src, pinned)) = existing_meta {
                let existing_source = if src == "manual" {
                    MemorySource::Manual
                } else {
                    MemorySource::Auto
                };
                if pinned || guard_auto_update(MemorySource::Auto, existing_source).is_err() {
                    continue;
                }
            }
            let _ = sqlx::query(
                "INSERT INTO memory_entries \
                   (id, tenant_id, user_id, project_id, section, slug, title, summary, source, \
                    content, pinned, is_sensitive, source_chat_id, valid_from, updated_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'auto', $9, false, $10, $11, now(), now()) \
                 ON CONFLICT (tenant_id, user_id, \
                   COALESCE(project_id, '00000000-0000-0000-0000-000000000000'::uuid), section, slug) \
                 WHERE superseded_at IS NULL AND slug <> '' \
                 DO UPDATE SET \
                   title = EXCLUDED.title, summary = EXCLUDED.summary, \
                   content = EXCLUDED.content, is_sensitive = EXCLUDED.is_sensitive, \
                   source_chat_id = EXCLUDED.source_chat_id, updated_at = now() \
                 WHERE memory_entries.source = 'auto' AND NOT memory_entries.pinned",
            )
            .bind(Uuid::now_v7())
            .bind(principal.tenant_id.as_uuid())
            .bind(principal.user_id.as_uuid())
            .bind(project_id)
            .bind(validated.section.as_str())
            .bind(&validated.slug)
            .bind(&validated.title)
            .bind(&validated.summary)
            .bind(&validated.content)
            .bind(validated.is_sensitive)
            .bind(session_id)
            .execute(tx.conn())
            .await;
        }
    }

    let _ = sqlx::query(
        "UPDATE memory_extraction_jobs SET status = 'done', processed_at = now() WHERE id = $1",
    )
    .bind(job_id)
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
    if let Some(call) = &planned_call {
        // The outbox only claims live, non-incognito sessions, so this row is never incognito.
        record_memory_usage(&state, &principal, call, false).await;
    }
}
