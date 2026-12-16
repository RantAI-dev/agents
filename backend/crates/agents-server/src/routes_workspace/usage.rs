//! Usage accounting for LLM calls that are not a chat turn.
//!
//! Chat writes its own row inside the persist transaction and names no purpose, so it stays
//! `chat` via the column default. Side calls (memory extraction, agent drafts, and later the
//! decision engine and guards) record here so their cost is never invisible.
//!
//! Incognito is skipped in one place, like `chat_stream` does, so no caller can forget it: a turn
//! that promised not to be kept must not leave a usage trace either.

use agents_db::TenantTx;
use agents_llm::TokenUsage;
use uuid::Uuid;

/// Purpose tag of a usage row. The strings match the `usage_events.purpose` check constraint; a
/// new purpose is added here with its first caller, never ahead of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UsagePurpose {
    Memory,
    Draft,
    /// The per-turn routing + L1 policy call (`docs/design/decision-engine.md` §5).
    Decision,
    /// One L2 safety-model call (`docs/design/decision-engine.md` §4.2).
    Guard,
    /// One agent or judge call made by an eval run (`docs/design/agent-evals-v2.md`).
    Eval,
    /// The one automatic repair of a Prism whose build check failed.
    PrismRepair,
    /// One scoped Motion edit proposal generation call.
    PrismMotionProposal,
}

impl UsagePurpose {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Draft => "draft",
            Self::Decision => "decision",
            Self::Guard => "guard",
            Self::Eval => "eval",
            Self::PrismRepair => "prism_repair",
            Self::PrismMotionProposal => "prism_motion_proposal",
        }
    }
}

/// The facts a side call knows about itself, apart from the tokens it spent.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SideUsage<'a> {
    pub(crate) agent_id: Option<Uuid>,
    pub(crate) is_incognito: bool,
    pub(crate) provider_family: &'a str,
    pub(crate) catalog_model: &'a str,
    pub(crate) purpose: UsagePurpose,
    /// The provider's own price for this call in micro-USD, when it reported one. `0` means "not
    /// reported": the token columns are then the only record, which is all a chat provider gives.
    pub(crate) cost_micro_usd: i64,
}

/// Records one side call inside the caller's tenant transaction.
///
/// Tenant and user come from [`TenantTx`], which is already pinned to both and is the only source
/// guaranteed to satisfy RLS. The row is written with `occurred_at = now()`, so it lands in the
/// current monthly partition.
///
/// # Errors
/// Returns the `sqlx` error when the insert fails; callers decide whether accounting failure must
/// fail the request or only be logged.
pub(crate) async fn record_side_usage(
    tx: &mut TenantTx<'_>,
    side: SideUsage<'_>,
    usage: TokenUsage,
) -> Result<(), sqlx::Error> {
    if side.is_incognito {
        return Ok(());
    }
    let tenant_id = tx.tenant_id().as_uuid();
    let Some(user_id) = tx.user_id() else {
        // usage_events.user_id is NOT NULL; every side call runs inside a user-scoped tx.
        return Err(sqlx::Error::Protocol(
            "side usage needs a user-scoped tenant transaction".to_owned(),
        ));
    };
    let user_id = user_id.as_uuid();
    sqlx::query(
        "INSERT INTO usage_events \
         (id, tenant_id, user_id, run_id, provider_family, catalog_model, \
          input_tokens, cache_read_tokens, output_tokens, reasoning_tokens, \
          agent_id, purpose, cost_micro_usd, occurred_at) \
         VALUES ($1, $2, $3, NULL, $4, $5, $6, $7, $8, $9, $10, $11, $12, now())",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(user_id)
    .bind(side.provider_family)
    .bind(side.catalog_model)
    .bind(i64::try_from(usage.input_tokens).unwrap_or(i64::MAX))
    .bind(i64::try_from(usage.cache_read_tokens).unwrap_or(i64::MAX))
    .bind(i64::try_from(usage.output_tokens).unwrap_or(i64::MAX))
    .bind(i64::try_from(usage.reasoning_tokens).unwrap_or(i64::MAX))
    .bind(side.agent_id)
    .bind(side.purpose.as_str())
    .bind(side.cost_micro_usd.max(0))
    .execute(tx.conn())
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use agents_db::DbPool;
    use agents_kernel::{TenantId, UserId};
    use agents_llm::{TokenUsage, UsageSource};

    use super::*;

    type TestResult<T = ()> = Result<T, Box<dyn Error>>;

    struct Fixture {
        pool: DbPool,
        tenant: TenantId,
        user: UserId,
    }

    impl Fixture {
        async fn new() -> TestResult<Option<Self>> {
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
            let pool = DbPool::connect(&app_url, 2).await?;
            let tenant = TenantId::new();
            let user = UserId::new();
            sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Usage tests')")
                .bind(tenant.as_uuid())
                .bind(format!("usage-test-{tenant}"))
                .execute(migrator.raw_pool())
                .await?;
            sqlx::query(
                "INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Usage User')",
            )
            .bind(user.as_uuid())
            .bind(format!("{user}@example.test"))
            .execute(migrator.raw_pool())
            .await?;
            Ok(Some(Self { pool, tenant, user }))
        }

        async fn record(&self, is_incognito: bool, purpose: UsagePurpose) -> TestResult {
            let mut tx = self.pool.begin_tenant(self.tenant, Some(self.user)).await?;
            record_side_usage(
                &mut tx,
                SideUsage {
                    agent_id: None,
                    is_incognito,
                    provider_family: "stub-provider",
                    catalog_model: "stub-model",
                    purpose,
                    cost_micro_usd: 0,
                },
                TokenUsage {
                    input_tokens: 12,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    output_tokens: 3,
                    reasoning_tokens: 0,
                    source: UsageSource::Provider,
                },
            )
            .await?;
            tx.commit().await?;
            Ok(())
        }

        /// Reads as the tenant, not as the migrator: `usage_events` is `FORCE ROW LEVEL SECURITY`,
        /// so an unfiltered owner session would see nothing and the negative assertion would pass
        /// for the wrong reason.
        async fn purposes(&self) -> TestResult<Vec<String>> {
            let mut tx = self.pool.begin_tenant(self.tenant, Some(self.user)).await?;
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT purpose, catalog_model FROM usage_events WHERE tenant_id = $1 \
                 ORDER BY occurred_at",
            )
            .bind(self.tenant.as_uuid())
            .fetch_all(tx.conn())
            .await?;
            tx.commit().await?;
            Ok(rows
                .into_iter()
                .map(|(purpose, model)| {
                    assert_eq!(model, "stub-model");
                    purpose
                })
                .collect())
        }
    }

    #[tokio::test]
    async fn records_side_calls_with_purpose_and_skips_incognito() -> TestResult {
        let Some(fixture) = Fixture::new().await? else {
            return Ok(());
        };

        fixture.record(true, UsagePurpose::Memory).await?;
        assert_eq!(
            fixture.purposes().await?,
            Vec::<String>::new(),
            "an incognito side call must leave no usage row"
        );

        // Positive control: the same call outside incognito does write a row.
        fixture.record(false, UsagePurpose::Memory).await?;
        fixture.record(false, UsagePurpose::Draft).await?;
        fixture.record(false, UsagePurpose::Decision).await?;
        assert_eq!(
            fixture.purposes().await?,
            vec![
                "memory".to_owned(),
                "draft".to_owned(),
                "decision".to_owned()
            ]
        );
        Ok(())
    }
}
