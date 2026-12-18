//! Stores one finished turn: its messages, the records around them and the end of the run, in one
//! transaction. A stopped turn goes through here like any other, so the rules about what may be
//! kept cannot differ between the two.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::MessageId;
use uuid::Uuid;

use super::super::answer_outcome::RunAnswer;
use super::super::chat_context::ChatContext;
use super::super::chat_grounding::attachments_still_there;
use super::super::decision::RoutedTurn;
use super::super::memory_engine::{enqueue_memory_extraction, update_session_summary_index};
use super::super::memory_stage::StagedMemory;
use super::super::run_store::{RunEnd, RunKey, RunStatus, finish, lock};
use super::message_store::{ChatMessageInsert, insert_chat_message};
use crate::AppState;
use crate::routes_prisms_billing::motion_storyboard_turn;
use crate::routes_prisms_billing::prism_occurrence::record_conflict;
use crate::routes_prisms_billing::prism_save::{
    ArtifactSaveBase, KnownPrism, SaveOutcome, save_answer_artifact,
};
use crate::routes_prisms_billing::prism_validate::PendingPrismCheck;
use crate::routes_prisms_billing::shared::tenant_tx;
use agents_sandbox::artifact_tags::{
    ParsedArtifact, kind_slug, parse_answer_artifacts, single_fenced_artifact,
};

/// Everything the turn knows once its answer is final.
pub(super) struct TurnRecord<'a> {
    pub user_text: &'a str,
    pub masked_prompt: &'a str,
    pub reply: &'a str,
    pub answer: &'a RunAnswer,
    /// What the memory tools saved or deleted during the turn.
    pub memory: &'a StagedMemory,
    pub chat: &'a ChatContext,
    pub route: &'a RoutedTurn,
    /// Whether the topic and safety checks of the question had answered.
    pub checked: bool,
    pub model: &'a str,
    pub provider_family: &'a str,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub failed: bool,
    /// The model stopped at its output limit; the stored partial is kept but counts for nothing
    /// that needs a finished answer (scoring, memory).
    pub truncated: bool,
    /// Artifact ordinals the tool loop closed synthetically between steps: drafts, never saved.
    pub prism_draft_ordinals: &'a [i32],
    pub record_usage: bool,
    pub input_blocked: bool,
    pub prompt_revs: Option<&'a str>,
}

pub(super) struct StoredTurn {
    pub status: RunStatus,
    pub user_message_id: MessageId,
    /// `None` for a turn stopped before any answer text existed.
    pub assistant_message_id: Option<MessageId>,
    pub extraction_job: Option<Uuid>,
    /// Answer artifacts saved in the turn transaction, to be validated (and repaired once)
    /// after the commit by a background pass that cannot delay the turn's last frame.
    pub pending_prism_checks: Vec<PendingPrismCheck>,
    /// Motion Prism versions created by this turn, for post-commit mapping and artifact work.
    pub pending_motion_versions: Vec<(Uuid, i32)>,
}

/// Saves one artifact of the answer behind a savepoint: an answer is kept even when its Prism is
/// not, and the save endpoint repairs that when the card is opened.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per fact the save base is built from"
)]
async fn save_artifact(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    chat_id: Uuid,
    run_id: Uuid,
    message_id: MessageId,
    chat: &ChatContext,
    artifact: &ParsedArtifact,
    model: &str,
    artifact_total: usize,
    pending_motion_versions: &mut Vec<(Uuid, i32)>,
) -> Option<PendingPrismCheck> {
    let ordinal = artifact.ordinal;
    if sqlx::query("SAVEPOINT prism_save")
        .execute(tx.conn())
        .await
        .is_err()
    {
        tracing::warn!(ordinal, %chat_id, "answer artifact savepoint failed");
        return None;
    }
    let mut base = ArtifactSaveBase {
        design_system_id: chat.design_system_id,
        design_snapshot: chat.design_snapshot.clone(),
        refresh_design: chat.refresh_design,
        replace_newer: false,
        turn_run_id: Some(run_id),
        turn_message_id: Some(message_id.as_uuid()),
        model: Some(model.to_owned()),
        known_prisms: Some(
            chat.prism_turn
                .known
                .iter()
                .map(|known| KnownPrism {
                    prism_id: known.prism_id,
                    shown_version: known.shown_version,
                    head_version: Some(known.version),
                })
                .collect(),
        ),
        ..ArtifactSaveBase::default()
    };
    // The version the prompt carried is the known one, so only a head that moved since conflicts.
    // An edit the person asked for goes to the Prism they named, whatever id the answer used.
    let kind = kind_slug(artifact.kind);
    let edit = chat
        .prism_turn
        .edit_target
        .as_ref()
        .filter(|edit| artifact_total == 1 && edit.kind == kind);
    if let Some(edit) = edit {
        base.known_prism_id = Some(edit.prism_id);
        base.expected_head = Some(edit.head_version);
        base.explicit_prism_id = Some(edit.prism_id);
        base.explicit_kind = Some(edit.kind.clone());
        base.explicit_restore = edit.restore;
    } else if let Some(known) = chat
        .prism_turn
        .known
        .iter()
        .find(|known| known.tag_id.is_some() && known.tag_id == artifact.named_slug)
        .filter(|known| known.kind == kind)
    {
        base.known_prism_id = Some(known.prism_id);
        base.expected_head = Some(known.version);
    }
    // The transcript keeps the placeholders; only the Prism body gets this turn's originals back.
    let restored = ParsedArtifact {
        slug: artifact.slug.clone(),
        named_slug: artifact.named_slug.clone(),
        kind: artifact.kind,
        title: artifact.title.clone(),
        body: chat.prism_turn.placeholders.restore(&artifact.body),
        language: artifact.language,
        language_named: artifact.language_named,
        incomplete: artifact.incomplete,
        saveable: artifact.saveable,
        unnamed: artifact.unnamed,
        ordinal: artifact.ordinal,
        from_fence: artifact.from_fence,
    };
    let saved = save_answer_artifact(
        tx,
        principal,
        chat_id,
        message_id.as_uuid(),
        ordinal,
        &restored,
        &base,
    )
    .await;
    let pending = match &saved {
        Err(err) => {
            tracing::warn!(ordinal, %chat_id, code = err.code.as_str(), "answer artifact not saved");
            let _ = sqlx::query("ROLLBACK TO SAVEPOINT prism_save")
                .execute(tx.conn())
                .await;
            None
        }
        Ok(SaveOutcome::Saved(saved)) if saved.created_new => {
            if saved.kind == "motion" {
                pending_motion_versions.push((saved.prism_id, saved.version));
            }
            Some(PendingPrismCheck {
                chat_id,
                message_id: message_id.as_uuid().to_string(),
                ordinal,
                prism_id: saved.prism_id,
                version: saved.version,
            })
        }
        Ok(SaveOutcome::Saved(_)) => None,
        Ok(SaveOutcome::Conflict {
            binding_key,
            prism_id,
            latest_version,
            base_version,
            ..
        }) => {
            if record_conflict(
                tx,
                principal,
                chat_id,
                message_id.as_uuid(),
                &restored,
                binding_key,
                *prism_id,
                *latest_version,
                *base_version,
            )
            .await
            .is_err()
            {
                tracing::warn!(ordinal, %chat_id, "answer artifact conflict not recorded");
                let _ = sqlx::query("ROLLBACK TO SAVEPOINT prism_save")
                    .execute(tx.conn())
                    .await;
            }
            None
        }
        Ok(_) => None,
    };
    let _ = sqlx::query("RELEASE SAVEPOINT prism_save")
        .execute(tx.conn())
        .await;
    pending
}

/// # Errors
/// Returns `()` when nothing was stored: the chat is gone, the run was ended by someone else, or the
/// database refused.
pub(super) async fn store_turn(
    state: &AppState,
    principal: &Principal,
    key: RunKey,
    turn: &TurnRecord<'_>,
) -> Result<StoredTurn, ()> {
    let TurnRecord {
        answer,
        chat,
        route,
        ..
    } = *turn;
    let mut tx = tenant_tx(state, principal).await.map_err(|_| ())?;
    // The lock decides between this end and a Stop: whichever comes first is the run's end.
    let status = match lock(&mut tx, key).await? {
        RunStatus::Running if turn.failed => RunStatus::Failed,
        RunStatus::Running => RunStatus::Completed,
        RunStatus::Cancelled => RunStatus::Cancelled,
        RunStatus::Completed | RunStatus::Failed => return Err(()),
    };
    let stopped = status == RunStatus::Cancelled;
    let truncated = turn.truncated && status == RunStatus::Completed;
    // Serialize concurrent appends on the same session so MAX(seq)+1 never collides.
    let locked = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM chat_sessions \
         WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL \
           AND (expires_at IS NULL OR expires_at > now()) FOR UPDATE",
    )
    .bind(key.session_id)
    .bind(principal.user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ())?;
    if locked.is_none() {
        return Err(());
    }
    let next_seq = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM chat_messages WHERE session_id = $1",
    )
    .bind(key.session_id)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| ())?;

    // Some of them can have gone while the model answered.
    let attachments = attachments_still_there(
        &mut tx,
        principal.user_id,
        (key.session_id, chat.is_incognito),
        &chat.attachments,
    )
    .await
    .map_err(|_| ())?;

    let user_message_id = MessageId::new();
    let assistant_message_id = MessageId::new();
    // Refused before a model, or answered and then withdrawn: either way nothing of the turn may be
    // remembered, though a withdrawn answer leaves its question in this chat's own history. A turn
    // its author stopped is not remembered either.
    let withheld = turn.input_blocked
        || route.blocked_reason.is_some()
        || answer.retraction_reason().is_some()
        || stopped;
    // The version belongs to the agent that ran, so it is only stored next to that agent.
    let scorable_version = chat.agent_version_id.filter(|_| {
        status == RunStatus::Completed && !withheld && !truncated && route.agent_id == chat.agent_id
    });
    let exclude_from_memory =
        chat.is_incognito || !chat.memory_policy.enqueue_extraction || withheld;
    let assistant_content = answer.persisted_content(turn.reply);
    // A withdrawal leaves its tombstone also when the turn was stopped; only an answer that never
    // began leaves no row.
    let has_answer =
        !stopped || answer.retraction_reason().is_some() || !assistant_content.trim().is_empty();
    // Only a kept answer's closed artifacts save, parsed from the masked text being stored.
    let prism_eligible = has_answer
        && status == RunStatus::Completed
        && !stopped
        && !truncated
        && answer.retraction_reason().is_none()
        && !chat.is_incognito
        // Prisms off for this turn (setting and no intent) saves nothing: the
        // answer's tags stay plain text and only an explicit save after `done`
        // may still persist them through the save endpoint.
        && chat.prism_turn.enabled;
    let motion_authoring =
        crate::routes_prisms_billing::motion_gate::effective_switches(principal.tenant_id)
            .authoring;
    let (prism_artifacts, storyboard_artifacts) = if prism_eligible {
        let parsed = parse_answer_artifacts(&assistant_content);
        let had_tag = !parsed.is_empty();
        let mut artifacts: Vec<ParsedArtifact> = Vec::new();
        let mut storyboards: Vec<(i32, String)> = Vec::new();
        for artifact in parsed
            .into_iter()
            .filter(|a| a.saveable && !turn.prism_draft_ordinals.contains(&a.ordinal))
        {
            if artifact.kind == agents_prism::PrismKind::Motion {
                if !motion_authoring {
                    continue;
                }
                let restored = chat.prism_turn.placeholders.restore(&artifact.body);
                if motion_storyboard_turn::is_storyboard_body(&restored) {
                    storyboards.push((artifact.ordinal, restored));
                    continue;
                }
            }
            artifacts.push(artifact);
        }
        if !had_tag
            && artifacts.is_empty()
            && chat.prism_turn.create_intent
            && let Some(fence) = single_fenced_artifact(&assistant_content)
        {
            artifacts.push(fence);
        }
        (artifacts, storyboards)
    } else {
        (Vec::new(), Vec::new())
    };
    let stop_mark = stopped.then_some(if turn.checked { "checked" } else { "unchecked" });
    insert_chat_message(
        &mut tx,
        key.session_id,
        ChatMessageInsert {
            id: user_message_id.as_uuid(),
            seq: next_seq,
            role: "user",
            content: turn.user_text.to_owned(),
            exclude_from_memory,
            citations: &[],
            attachments: &attachments,
            status: "active",
            retraction_reason: None,
            // The user row names no agent; the assistant row records which agent answered and why,
            // so a later turn can be sticky and the client can show "Answered by X" from history
            // (§3.4).
            routed_agent_id: None,
            route_step: None,
            decision_id: None,
            agent_version_id: None,
            stopped: stop_mark.filter(|_| !has_answer),
            finish_outcome: None,
            prism_draft_ordinals: &[],
            model: None,
            request_context: Some(&chat.request_context),
        },
    )
    .await
    .map_err(|_| ())?;
    if has_answer {
        insert_chat_message(
            &mut tx,
            key.session_id,
            ChatMessageInsert {
                id: assistant_message_id.as_uuid(),
                seq: next_seq.saturating_add(1),
                role: "assistant",
                content: assistant_content,
                exclude_from_memory,
                citations: if chat.is_incognito {
                    &[]
                } else {
                    &chat.citations
                },
                attachments: &[],
                status: answer.message_status(),
                retraction_reason: answer.retraction_reason(),
                routed_agent_id: route.agent_id,
                route_step: Some(route.step),
                decision_id: route.decision_id,
                agent_version_id: scorable_version,
                stopped: stop_mark,
                finish_outcome: stored_finish_outcome(
                    status,
                    stopped,
                    answer.retraction_reason().is_some(),
                    truncated,
                ),
                prism_draft_ordinals: turn.prism_draft_ordinals,
                model: Some(turn.model),
                request_context: None,
            },
        )
        .await
        .map_err(|_| ())?;
    }
    if !chat.is_incognito {
        let base_handle_offset = crate::routes_assets::registration::base_handle_max(
            &mut tx,
            chat.prism_turn.edit_target.as_ref(),
        )
        .await
        .map_err(|_| ())?;
        let selections = chat
            .request_context
            .asset_selections
            .as_deref()
            .unwrap_or(&[]);
        let asset_message_id = if has_answer {
            assistant_message_id.as_uuid()
        } else {
            user_message_id.as_uuid()
        };
        crate::routes_assets::registration::register_turn_assets(
            &mut tx,
            principal,
            key.session_id,
            key.run_id.as_uuid(),
            user_message_id.as_uuid(),
            asset_message_id,
            &attachments,
            selections,
            base_handle_offset,
        )
        .await
        .map_err(|_| ())?;
    }
    for (ordinal, body) in &storyboard_artifacts {
        if sqlx::query("SAVEPOINT storyboard_save")
            .execute(tx.conn())
            .await
            .is_err()
        {
            tracing::warn!(%key.session_id, ordinal, "storyboard savepoint failed");
            continue;
        }
        if let Err(err) = motion_storyboard_turn::save_turn_storyboard(
            &mut tx,
            principal,
            key.session_id,
            assistant_message_id.as_uuid(),
            *ordinal,
            body,
            chat.design_system_id,
            chat.design_snapshot.clone(),
            turn.model,
        )
        .await
        {
            tracing::warn!(
                chat_id = %key.session_id,
                ordinal,
                code = err.code.as_str(),
                "storyboard artifact not saved"
            );
            let _ = sqlx::query("ROLLBACK TO SAVEPOINT storyboard_save")
                .execute(tx.conn())
                .await;
        }
        let _ = sqlx::query("RELEASE SAVEPOINT storyboard_save")
            .execute(tx.conn())
            .await;
    }
    let artifact_total = prism_artifacts.len();
    let mut pending_prism_checks = Vec::new();
    let mut pending_motion_versions = Vec::new();
    for artifact in &prism_artifacts {
        if let Some(pending) = save_artifact(
            &mut tx,
            principal,
            key.session_id,
            key.run_id.as_uuid(),
            assistant_message_id,
            chat,
            artifact,
            turn.model,
            artifact_total,
            &mut pending_motion_versions,
        )
        .await
        {
            pending_prism_checks.push(pending);
        }
    }
    // The retained copy of a withdrawn answer (§4.3 step 4). Same transaction as the tombstone: the
    // row either lands with the retraction or not at all, so a message can never be withdrawn while
    // the copy the tenant asked for is missing. A key failure fails the turn for the same reason.
    if let Some(reason_code) = answer.retraction_reason() {
        let text = answer
            .retained_text(turn.reply, turn.masked_prompt)
            .ok_or(())?;
        let retained = super::super::retention::prepare(
            state,
            principal.tenant_id,
            route.retracted_retention,
            chat.is_incognito,
            assistant_message_id.as_uuid(),
            reason_code,
            &text,
        )?;
        if let Some(retained) = &retained {
            super::super::retention::store(&mut tx, retained).await?;
        }
    }
    if route.has_decision
        && let Some(decision_id) = route.decision_id
    {
        insert_decision_event(&mut tx, principal, key.session_id, route, decision_id).await?;
    }
    if !attachments.is_empty() {
        let attached_ids: Vec<Uuid> = attachments.iter().map(|a| a.id).collect();
        sqlx::query(
            // A file can be uploaded before Incognito is switched on or off; the chat it is sent in
            // decides how long it is kept.
            "UPDATE chat_attachments f \
             SET chat_id = s.id, is_incognito = s.is_incognito, expires_at = s.expires_at \
             FROM chat_sessions s \
             WHERE s.id = $1 AND f.id = ANY($2) AND f.user_id = $3 AND f.chat_id IS NULL",
        )
        .bind(key.session_id)
        .bind(&attached_ids)
        .bind(principal.user_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| ())?;
    }

    // Incognito suppresses caller-safe usage telemetry entirely; a refused turn never called a
    // model, so it has no chat usage to record.
    if !chat.is_incognito && turn.record_usage {
        sqlx::query(
            "INSERT INTO usage_events \
             (id, tenant_id, user_id, run_id, provider_family, catalog_model, \
              input_tokens, output_tokens, agent_id, agent_version_id, occurred_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now())",
        )
        .bind(Uuid::now_v7())
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(key.run_id.as_uuid())
        .bind(turn.provider_family)
        .bind(turn.model)
        .bind(i64::try_from(turn.input_tokens).unwrap_or(0))
        .bind(i64::try_from(turn.output_tokens).unwrap_or(0))
        .bind(chat.agent_id)
        .bind(chat.agent_version_id)
        .execute(tx.conn())
        .await
        .map_err(|_| ())?;
    }
    finish(
        &mut tx,
        key,
        &RunEnd {
            status,
            last_seq: if has_answer {
                next_seq.saturating_add(1)
            } else {
                next_seq
            },
            agent_id: chat.agent_id,
            agent_version_id: chat.agent_version_id,
            prompt_revs: turn.prompt_revs,
        },
    )
    .await?;
    update_session_summary_index(
        &mut tx,
        key.session_id,
        chat.is_incognito,
        exclude_from_memory,
        turn.user_text,
    )
    .await
    .map_err(|_| ())?;
    // The model was told that these changes wait for the end. A failed turn has no answer to show for
    // them, so it keeps none either.
    if status == RunStatus::Completed && !withheld && !truncated {
        turn.memory
            .apply(&mut tx, principal)
            .await
            .map_err(|_| ())?;
    }
    // Nor may a background extraction call read it.
    let extraction_job = if withheld || truncated {
        None
    } else {
        enqueue_memory_extraction(
            &mut tx,
            principal,
            key.session_id,
            chat.project_id,
            user_message_id.as_uuid(),
            chat.memory_policy,
        )
        .await
        .map_err(|_| ())?
    };
    tx.commit().await.map_err(|_| ())?;
    Ok(StoredTurn {
        status,
        user_message_id,
        assistant_message_id: has_answer.then_some(assistant_message_id),
        extraction_job,
        pending_prism_checks,
        pending_motion_versions,
    })
}

/// Writes the tenancy-scoped audit row for one turn that called the router.
///
/// The row carries no prompt text: categories, the agents considered and the numbers are the whole
/// record (§7 "Decision log"). It is inserted in the same transaction as the messages, so a message
/// never points at a decision that was not stored.
async fn insert_decision_event(
    tx: &mut agents_db::TenantTx<'_>,
    principal: &Principal,
    session_id: Uuid,
    route: &RoutedTurn,
    decision_id: Uuid,
) -> Result<(), ()> {
    sqlx::query(
        "INSERT INTO decision_events \
         (id, tenant_id, session_id, user_id, policy_version, route_step, agent_ids, confidence, \
          policy_action, categories, model, latency_ms, engine, shadow_engine, shadow_agent_id, \
          shadow_latency_ms, agreed, prompt_rev, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, \
                 now())",
    )
    .bind(decision_id)
    .bind(principal.tenant_id.as_uuid())
    .bind(session_id)
    .bind(principal.user_id.as_uuid())
    .bind(route.policy_version)
    .bind(route.step)
    .bind(&route.answering_agents)
    .bind(route.confidence)
    .bind(route.policy_action)
    .bind(&route.categories)
    .bind(&route.decision_model)
    .bind(route.latency_ms)
    .bind(route.engine)
    .bind(route.shadow_engine())
    .bind(route.shadow_agent_id())
    .bind(route.shadow_latency_ms())
    .bind(route.agreed())
    .bind(&route.prompt_rev)
    .execute(tx.conn())
    .await
    .map_err(|_| ())?;
    Ok(())
}

/// How a stored assistant answer ended. A stopped turn already says so in `stopped`, and a
/// withdrawn answer has no ending worth reading, so both store nothing.
fn stored_finish_outcome(
    status: RunStatus,
    stopped: bool,
    retracted: bool,
    truncated: bool,
) -> Option<&'static str> {
    if stopped || retracted {
        return None;
    }
    match status {
        RunStatus::Failed => Some("failed"),
        RunStatus::Completed if truncated => Some("truncated"),
        RunStatus::Completed => Some("completed"),
        RunStatus::Running | RunStatus::Cancelled => None,
    }
}

#[cfg(test)]
mod tests {
    use super::stored_finish_outcome;
    use crate::routes_workspace::run_store::RunStatus;

    #[test]
    fn how_the_answer_ended_survives_the_store() {
        assert_eq!(
            stored_finish_outcome(RunStatus::Completed, false, false, false),
            Some("completed")
        );
        assert_eq!(
            stored_finish_outcome(RunStatus::Failed, false, false, false),
            Some("failed")
        );
        assert_eq!(
            stored_finish_outcome(RunStatus::Completed, false, false, true),
            Some("truncated")
        );
        // Stopped dominates (its own column), retracted answers name no ending, and a stop that
        // won over a truncation is a stop, not a cut-off.
        assert_eq!(
            stored_finish_outcome(RunStatus::Cancelled, true, false, true),
            None
        );
        assert_eq!(
            stored_finish_outcome(RunStatus::Completed, false, true, true),
            None
        );
    }
}
