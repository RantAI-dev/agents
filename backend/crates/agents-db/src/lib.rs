//! PostgreSQL 18 database boundary — the SOLE crate permitted to hold `sqlx::PgPool`.
//!
//! Every tenant-scoped store in vertical crates takes `&mut TenantTx<'_>`, which opens a short
//! transaction pinned via `SELECT set_config('app.tenant_id', $1::text, true), set_config('app.user_id', $2::text, true)`.

#![allow(
    clippy::disallowed_types,
    reason = "agents-db is the sole crate allowed to own sqlx::PgPool"
)]

pub mod ai_policy;
pub mod audit;
pub mod federation;
pub mod guard_endpoint;
mod preflight;
pub mod rbac;
pub mod retracted;

use agents_kernel::{SessionId, TenantId, UserId};
use chrono::{DateTime, Utc};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedIdpRoute {
    pub tenant_id: TenantId,
    pub provider_id: Uuid,
    pub kind: String,
    pub issuer_url: String,
    pub client_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInUserRow {
    pub user_id: UserId,
    pub password_hash: Option<String>,
    pub display_name: String,
    pub default_tenant_id: TenantId,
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
        preflight::preflight_before_0062(&self.pool).await?;
        sqlx::migrate!("./migrations").run(&self.pool).await?;
        Ok(())
    }

    /// Runs embedded migrations up to and including `max_version` (test helper for verifying
    /// real schema upgrades such as `0061 -> latest` and `0062 -> latest` on isolated databases).
    ///
    /// # Errors
    /// Returns `DbError::Migrate` if any migration fails.
    #[doc(hidden)]
    pub async fn migrate_up_to(&self, max_version: i64) -> Result<(), DbError> {
        let mut migrator = sqlx::migrate!("./migrations");
        let subset: Vec<_> = migrator
            .migrations
            .iter()
            .filter(|m| m.version <= max_version)
            .cloned()
            .collect();
        migrator.migrations = std::borrow::Cow::Owned(subset);
        migrator.run(&self.pool).await?;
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

    /// Opens one tenant transaction at `REPEATABLE READ` so authorization, revisions and pinned
    /// context are read from a single consistent snapshot.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` if the transaction or tenant configuration cannot start.
    pub async fn begin_tenant_snapshot(
        &self,
        tenant_id: TenantId,
        user_id: Option<UserId>,
    ) -> Result<TenantTx<'_>, DbError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?;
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

    /// Registers a hashed session token in the pre-tenant lookup table via `SECURITY DEFINER`.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on database error.
    #[instrument(skip_all, fields(tenant_id = %tenant_id, session_id = %session_id))]
    #[allow(
        clippy::too_many_arguments,
        reason = "mirrors the exact SECURITY DEFINER SQL function signature"
    )]
    pub async fn register_session_token(
        &self,
        token_hash: &[u8],
        tenant_id: TenantId,
        user_id: UserId,
        session_id: SessionId,
        transport: &str,
        token_kind: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<(), DbError> {
        sqlx::query("SELECT register_session_token($1, $2, $3, $4, $5, $6, $7)")
            .bind(token_hash)
            .bind(tenant_id.as_uuid())
            .bind(user_id.as_uuid())
            .bind(session_id.as_uuid())
            .bind(transport)
            .bind(token_kind)
            .bind(expires_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Strict transport + token-kind pre-tenant lookup rejecting token-type confusion.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on database error.
    #[instrument(skip_all)]
    pub async fn lookup_session_token(
        &self,
        token_hash: &[u8],
        expected_transport: &str,
        expected_kind: &str,
    ) -> Result<Option<(TenantId, UserId, SessionId)>, DbError> {
        let row: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "SELECT tenant_id, user_id, session_id FROM lookup_session_token($1, $2, $3)",
        )
        .bind(token_hash)
        .bind(expected_transport)
        .bind(expected_kind)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(t, u, s)| {
            (
                TenantId::from_uuid(t),
                UserId::from_uuid(u),
                SessionId::from_uuid(s),
            )
        }))
    }

    /// Removes all pre-tenant lookup entries for a revoked session family.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on database error.
    #[instrument(skip_all, fields(session_id = %session_id))]
    pub async fn revoke_session_lookups(&self, session_id: SessionId) -> Result<(), DbError> {
        sqlx::query("SELECT revoke_session_lookups($1)")
            .bind(session_id.as_uuid())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Pre-tenant verified IdP domain lookup (only DNS-TXT-verified enabled providers match).
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on database error.
    #[instrument(skip_all)]
    pub async fn lookup_verified_idp_by_domain(
        &self,
        domain: &str,
    ) -> Result<Option<VerifiedIdpRoute>, DbError> {
        let row: Option<(Uuid, Uuid, String, String, String)> = sqlx::query_as(
            "SELECT tenant_id, provider_id, kind, issuer_url, client_id \
             FROM lookup_verified_idp_by_domain($1)",
        )
        .bind(domain)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(
            |(tenant_id, provider_id, kind, issuer_url, client_id)| VerifiedIdpRoute {
                tenant_id: TenantId::from_uuid(tenant_id),
                provider_id,
                kind,
                issuer_url,
                client_id,
            },
        ))
    }

    /// Pre-tenant email sign-in lookup returning active user credentials and default tenant.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on database error.
    #[instrument(skip_all)]
    pub async fn lookup_user_for_signin(
        &self,
        email: &str,
    ) -> Result<Option<SignInUserRow>, DbError> {
        let row: Option<(Uuid, Option<String>, String, Uuid)> = sqlx::query_as(
            "SELECT user_id, password_hash, display_name, default_tenant_id \
             FROM lookup_user_for_signin($1)",
        )
        .bind(email.trim().to_ascii_lowercase())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(
            |(user_id, password_hash, display_name, default_tenant_id)| SignInUserRow {
                user_id: UserId::from_uuid(user_id),
                password_hash,
                display_name,
                default_tenant_id: TenantId::from_uuid(default_tenant_id),
            },
        ))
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
