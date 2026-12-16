//! Pre-migration preflight guards for published migrations whose checksums must stay immutable.

use sqlx::PgPool;

use crate::DbError;

const LEGACY_SLUG_BACKFILL_SQL: &str =
    include_str!("../migrations/0063_prism_legacy_slug_unique_backfill.sql");

/// Normalizes legacy colon-containing Prism binding/occurrence slugs with collision-free
/// allocation BEFORE migration `0062` runs, without mutating `0062`'s published checksum.
///
/// When a database is upgrading from `<= 0061` and has a legacy colon slug whose 12-char AND
/// 16-char hash candidates are both already occupied, running `0062` directly would hit a
/// primary-key violation before `0063` ever executes. Running `0063`'s idempotent normalization
/// block in a transaction first resolves all legacy colon slugs safely so `0062` succeeds and
/// `0063` is a clean no-op. Already-migrated (`>= 0062`) databases skip this completely.
pub(crate) async fn preflight_before_0062(pool: &PgPool) -> Result<(), DbError> {
    let migrations_table_exists: bool =
        sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
            .fetch_one(pool)
            .await?;
    if !migrations_table_exists {
        return Ok(());
    }

    let applied_0062: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 62 AND success)",
    )
    .fetch_one(pool)
    .await?;
    if applied_0062 {
        return Ok(());
    }

    let tables_exist: bool = sqlx::query_scalar(
        "SELECT to_regclass('chat_prism_bindings') IS NOT NULL \
         AND to_regclass('chat_prism_occurrences') IS NOT NULL",
    )
    .fetch_one(pool)
    .await?;
    if !tables_exist {
        return Ok(());
    }

    let mut tx = pool.begin().await?;
    sqlx::raw_sql(LEGACY_SLUG_BACKFILL_SQL)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
