//! The one INSERT of a `chat_messages` row, shared by a user turn and its assistant answer.
//!
//! Kept apart from the streaming loop so the persisted status (`active` / `retracted`) and the
//! masked content are testable without an LLM in the way.

use agents_db::TenantTx;
use sqlx::types::Json;
use uuid::Uuid;

use super::super::common::{ChatAttachmentDto, ChatCitationDto};

pub(crate) struct ChatMessageInsert<'a> {
    pub id: Uuid,
    pub seq: i64,
    pub role: &'a str,
    pub content: String,
    pub exclude_from_memory: bool,
    pub citations: &'a [ChatCitationDto],
    pub attachments: &'a [ChatAttachmentDto],
    pub status: &'a str,
    pub retraction_reason: Option<&'a str>,
    /// The agent that produced an assistant answer, and the rule that chose it (§3.4).
    pub routed_agent_id: Option<Uuid>,
    pub route_step: Option<&'a str>,
    pub decision_id: Option<Uuid>,
    /// The published version that finished the answer; see `0046_answer_scores.sql`.
    pub agent_version_id: Option<Uuid>,
    /// Set on the last message of a turn the person stopped: `checked` or `unchecked`.
    pub stopped: Option<&'a str>,
    /// How an assistant answer ended (`completed`, `failed`, `truncated`); `None` on user rows,
    /// retracted and stopped answers, and legacy rows.
    pub finish_outcome: Option<&'a str>,
    /// Artifact ordinals a tool loop closed synthetically between steps.
    pub prism_draft_ordinals: &'a [i32],
    /// The model that generated an assistant answer, when known.
    pub model: Option<&'a str>,
    /// What a user turn asked for; `None` on assistant rows.
    pub request_context: Option<&'a super::super::common::StoredRequestContext>,
}

/// # Errors
/// Returns the driver error when the row violates the session, role or status constraint.
pub(crate) async fn insert_chat_message(
    tx: &mut TenantTx<'_>,
    session_id: Uuid,
    message: ChatMessageInsert<'_>,
) -> Result<(), sqlx::Error> {
    let request_context = message
        .request_context
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| sqlx::Error::Protocol("request context serialization".to_owned()))?;
    sqlx::query(
        "INSERT INTO chat_messages \
         (id, tenant_id, session_id, seq, role, content, exclude_from_memory, citations, \
          attachments, status, retraction_reason, routed_agent_id, route_step, decision_id, \
          stopped, agent_version_id, finish_outcome, prism_draft_ordinals, model, request_context) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20)",
    )
    .bind(message.id)
    .bind(tx.tenant_id().as_uuid())
    .bind(session_id)
    .bind(message.seq)
    .bind(message.role)
    .bind(Json(message.content))
    .bind(message.exclude_from_memory)
    .bind(Json(message.citations))
    .bind(Json(message.attachments))
    .bind(message.status)
    .bind(message.retraction_reason)
    .bind(message.routed_agent_id)
    .bind(message.route_step)
    .bind(message.decision_id)
    .bind(message.stopped)
    .bind(message.agent_version_id)
    .bind(message.finish_outcome)
    .bind(message.prism_draft_ordinals)
    .bind(message.model)
    .bind(request_context.map(Json))
    .execute(tx.conn())
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes_workspace::answer_outcome::{AnswerOutcome, AppliedRedaction, RunAnswer};
    use agents_db::DbPool;
    use agents_kernel::{TenantId, UserId};
    use std::error::Error;

    struct Fixture {
        pool: DbPool,
        tenant: TenantId,
        user: UserId,
        session: Uuid,
    }

    impl Fixture {
        async fn new() -> Result<Option<Self>, Box<dyn Error>> {
            let (Ok(migrator_url), Ok(app_url)) = (
                std::env::var("MIGRATOR_DATABASE_URL"),
                std::env::var("DATABASE_URL"),
            ) else {
                assert!(
                    std::env::var("CI").is_err(),
                    "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
                );
                return Ok(None);
            };
            let migrator = DbPool::connect(&migrator_url, 2).await?;
            migrator.migrate().await?;
            let pool = DbPool::connect(&app_url, 4).await?;
            let tenant = TenantId::new();
            let user = UserId::new();
            let slug = format!("answer-outcome-{}", Uuid::now_v7().simple());
            sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Answer outcome')")
                .bind(tenant.as_uuid())
                .bind(&slug)
                .execute(migrator.raw_pool())
                .await?;
            sqlx::query(
                "INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Answer outcome')",
            )
            .bind(user.as_uuid())
            .bind(format!("{}-{slug}@example.test", user.as_uuid()))
            .execute(migrator.raw_pool())
            .await?;
            let session = Uuid::now_v7();
            let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
            sqlx::query(
                "INSERT INTO chat_sessions (id, tenant_id, user_id, title) \
                 VALUES ($1, $2, $3, 'answer outcome')",
            )
            .bind(session)
            .bind(tenant.as_uuid())
            .bind(user.as_uuid())
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
            Ok(Some(Self {
                pool,
                tenant,
                user,
                session,
            }))
        }

        async fn insert(&self, message: ChatMessageInsert<'_>) -> Result<(), Box<dyn Error>> {
            let mut tx = self.pool.begin_tenant(self.tenant, Some(self.user)).await?;
            insert_chat_message(&mut tx, self.session, message).await?;
            tx.commit().await?;
            Ok(())
        }

        async fn stored(
            &self,
            id: Uuid,
        ) -> Result<Option<(String, String, Option<String>, Option<String>)>, Box<dyn Error>>
        {
            let mut tx = self.pool.begin_tenant(self.tenant, Some(self.user)).await?;
            let row = sqlx::query_as(
                "SELECT content #>> '{}'::text[], status, retraction_reason, finish_outcome \
                 FROM chat_messages WHERE id = $1",
            )
            .bind(id)
            .fetch_optional(tx.conn())
            .await?;
            tx.commit().await?;
            Ok(row)
        }

        async fn user_message(&self) -> Result<Uuid, Box<dyn Error>> {
            let id = Uuid::now_v7();
            self.insert(ChatMessageInsert {
                id,
                seq: 1,
                role: "user",
                content: "question".to_owned(),
                exclude_from_memory: false,
                citations: &[],
                attachments: &[],
                status: "active",
                retraction_reason: None,
                routed_agent_id: None,
                route_step: None,
                decision_id: None,
                agent_version_id: None,
                stopped: None,
                finish_outcome: None,
                prism_draft_ordinals: &[],
                model: None,
                request_context: None,
            })
            .await?;
            Ok(id)
        }
    }

    #[tokio::test]
    async fn retracted_run_persists_a_tombstone() -> Result<(), Box<dyn Error>> {
        let Some(fixture) = Fixture::new().await? else {
            return Ok(());
        };
        fixture.user_message().await?;
        let answer = RunAnswer::from_retraction(Some("org_policy".to_owned()));
        let id = Uuid::now_v7();
        fixture
            .insert(ChatMessageInsert {
                id,
                seq: 2,
                role: "assistant",
                content: answer.persisted_content("the withdrawn text"),
                exclude_from_memory: false,
                citations: &[],
                attachments: &[],
                status: answer.message_status(),
                retraction_reason: answer.retraction_reason(),
                routed_agent_id: None,
                route_step: None,
                decision_id: None,
                agent_version_id: None,
                stopped: None,
                finish_outcome: None,
                prism_draft_ordinals: &[],
                model: None,
                request_context: None,
            })
            .await?;

        let (content, status, reason, finish) =
            fixture.stored(id).await?.ok_or("message not stored")?;
        assert_eq!(content, "");
        assert_eq!(status, "retracted");
        assert_eq!(reason.as_deref(), Some("org_policy"));
        assert_eq!(finish, None, "a tombstone names no finish outcome");
        Ok(())
    }

    #[tokio::test]
    async fn delivered_run_persists_the_masked_answer() -> Result<(), Box<dyn Error>> {
        let Some(fixture) = Fixture::new().await? else {
            return Ok(());
        };
        fixture.user_message().await?;
        let answer = RunAnswer {
            outcome: AnswerOutcome::Delivered,
            redactions: vec![AppliedRedaction {
                start: 8,
                end: 24,
                label: "EMAIL".to_owned(),
                slot: 0,
            }],
        };
        let id = Uuid::now_v7();
        fixture
            .insert(ChatMessageInsert {
                id,
                seq: 2,
                role: "assistant",
                content: answer.persisted_content("Contact bob@example.test now"),
                exclude_from_memory: false,
                citations: &[],
                attachments: &[],
                status: answer.message_status(),
                retraction_reason: answer.retraction_reason(),
                routed_agent_id: None,
                route_step: None,
                decision_id: None,
                agent_version_id: None,
                stopped: None,
                finish_outcome: Some("completed"),
                prism_draft_ordinals: &[],
                model: None,
                request_context: None,
            })
            .await?;

        let (content, status, reason, finish) =
            fixture.stored(id).await?.ok_or("message not stored")?;
        assert_eq!(finish.as_deref(), Some("completed"));
        assert_eq!(content, "Contact [EMAIL] now");
        assert_eq!(status, "active");
        assert_eq!(reason, None);
        Ok(())
    }

    #[tokio::test]
    async fn cut_off_and_failed_partials_keep_how_they_ended() -> Result<(), Box<dyn Error>> {
        let Some(fixture) = Fixture::new().await? else {
            return Ok(());
        };
        fixture.user_message().await?;
        for (seq, outcome, partial) in [
            (2_i64, "truncated", "half an answer"),
            (3_i64, "failed", "a partial answer"),
        ] {
            let id = Uuid::now_v7();
            fixture
                .insert(ChatMessageInsert {
                    id,
                    seq,
                    role: "assistant",
                    content: partial.to_owned(),
                    exclude_from_memory: false,
                    citations: &[],
                    attachments: &[],
                    status: "active",
                    retraction_reason: None,
                    routed_agent_id: None,
                    route_step: None,
                    decision_id: None,
                    agent_version_id: None,
                    stopped: None,
                    finish_outcome: Some(outcome),
                    prism_draft_ordinals: &[],
                    model: None,
                    request_context: None,
                })
                .await?;
            let (content, status, _reason, finish) =
                fixture.stored(id).await?.ok_or("message not stored")?;
            assert_eq!(content, partial, "the partial text is kept");
            assert_eq!(status, "active");
            assert_eq!(finish.as_deref(), Some(outcome));
        }
        Ok(())
    }
}
