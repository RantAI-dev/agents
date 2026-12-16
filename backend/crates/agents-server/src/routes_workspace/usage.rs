//! Usage accounting for LLM calls that are not a chat turn: re-exported from the worker crate so
//! recovery and request paths write the same rows through one implementation.

pub(crate) use agents_worker::usage::{SideUsage, UsagePurpose, record_side_usage};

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
