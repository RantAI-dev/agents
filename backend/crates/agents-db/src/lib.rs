//! PostgreSQL 18 database boundary — the SOLE crate permitted to hold `sqlx::PgPool`.
//!
//! Every tenant-scoped store in vertical crates takes `&mut TenantTx<'_>`, which opens a short
//! transaction pinned via `SELECT set_config('app.tenant_id', $1::text, true), set_config('app.user_id', $2::text, true)`.

#![allow(
    clippy::disallowed_types,
    reason = "agents-db is the sole crate allowed to own sqlx::PgPool"
)]

use agents_kernel::{TenantId, UserId};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use tracing::instrument;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("database error")]
    Sqlx(#[from] sqlx::Error),
    #[error("migration error")]
    Migrate(#[from] sqlx::migrate::MigrateError),
}

/// Application pool connected as `rantai_app` (`NOSUPERUSER NOBYPASSRLS`).
#[derive(Clone)]
pub struct DbPool {
    pool: PgPool,
}

impl DbPool {
    /// Connects a pool with bounded connections and optional PgBouncer statement-cache override.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` if URL parsing or initial connection fails.
    pub async fn connect(database_url: &str, max_connections: u32) -> Result<Self, DbError> {
        let opts: PgConnectOptions = database_url.parse()?;
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .connect_with(opts)
            .await?;
        Ok(Self { pool })
    }

    /// Runs embedded migrations (must be called using a `rantai_migrator` connection).
    ///
    /// # Errors
    /// Returns `DbError::Migrate` if any migration fails.
    pub async fn migrate(&self) -> Result<(), DbError> {
        sqlx::migrate!("./migrations").run(&self.pool).await?;
        Ok(())
    }

    /// Health check (`SELECT 1`).
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` if the database is unreachable.
    pub async fn ping(&self) -> Result<(), DbError> {
        sqlx::query_scalar::<_, i32>("SELECT 1")
            .fetch_one(&self.pool)
            .await?;
        Ok(())
    }

    /// Begins a tenant-scoped transaction with transaction-local `app.tenant_id` & `app.user_id`.
    ///
    /// Never hold a `TenantTx` across an LLM stream or outbound HTTP call.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` if starting the transaction or setting session GUCs fails.
    #[instrument(skip_all, fields(tenant_id = %tenant_id))]
    pub async fn begin_tenant(
        &self,
        tenant_id: TenantId,
        user_id: Option<UserId>,
    ) -> Result<TenantTx<'_>, DbError> {
        let mut tx = self.pool.begin().await?;
        let user_str = user_id.map(|u| u.to_string()).unwrap_or_default();
        sqlx::query(
            "SELECT set_config('app.tenant_id', $1, true), set_config('app.user_id', $2, true)",
        )
        .bind(tenant_id.to_string())
        .bind(user_str)
        .execute(&mut *tx)
        .await?;
        Ok(TenantTx {
            tenant_id,
            user_id,
            tx,
        })
    }

    /// Pre-tenant session lookup via narrow `SECURITY DEFINER` function (never direct table SELECT).
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on database error.
    #[instrument(skip_all)]
    pub async fn lookup_session_tenant(
        &self,
        token_hash: &[u8],
    ) -> Result<Option<(TenantId, UserId)>, DbError> {
        let row: Option<(Uuid, Uuid)> =
            sqlx::query_as("SELECT tenant_id, user_id FROM lookup_session_tenant($1)")
                .bind(token_hash)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(t, u)| (TenantId::from_uuid(t), UserId::from_uuid(u))))
    }

    /// Executes an unscoped statement ONLY for internal test/migrator setup inside `agents-db`.
    #[must_use]
    pub fn raw_pool(&self) -> &PgPool {
        &self.pool
    }
}

/// A short transaction pinned to a single `(TenantId, Option<UserId>)` via PostgreSQL `set_config`.
pub struct TenantTx<'a> {
    tenant_id: TenantId,
    user_id: Option<UserId>,
    tx: Transaction<'a, Postgres>,
}

impl TenantTx<'_> {
    #[must_use]
    pub const fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    #[must_use]
    pub const fn user_id(&self) -> Option<UserId> {
        self.user_id
    }

    /// Mutable connection handle for `sqlx` queries inside this tenant-scoped transaction.
    pub fn conn(&mut self) -> &mut sqlx::PgConnection {
        &mut self.tx
    }

    /// Commits the tenant transaction.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` if commit fails.
    pub async fn commit(self) -> Result<(), DbError> {
        self.tx.commit().await?;
        Ok(())
    }

    /// Rolls back the tenant transaction explicitly.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` if rollback fails.
    pub async fn rollback(self) -> Result<(), DbError> {
        self.tx.rollback().await?;
        Ok(())
    }
}
