//! Dual-transport session families: `__Host-` cookies and rotating `rsa_`/`rsr_` bearer pairs.
//! Lookups are pre-tenant `SECURITY DEFINER` calls; family mutations lock the row with
//! `SELECT ... FOR UPDATE`. A 30-second grace window makes concurrent refreshes idempotent;
//! older replay revokes the family and appends a denial audit event.

use crate::{AuthError, AuthTransport, tokens};
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::{DbPool, TenantTx};
use agents_kernel::{SessionId, TenantId, UserId};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use subtle::ConstantTimeEq;
use tracing::instrument;
use utoipa::ToSchema;
use uuid::Uuid;

const ACCESS_TTL: Duration = Duration::minutes(15);
const REFRESH_TTL: Duration = Duration::days(30);
const COOKIE_TTL: Duration = Duration::days(30);
const PKCE_CODE_TTL: Duration = Duration::seconds(60);
const REFRESH_GRACE: Duration = Duration::seconds(30);

/// Client type recorded on a bearer session family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Web,
    Mobile,
    Cli,
}

impl ClientKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Mobile => "mobile",
            Self::Cli => "cli",
        }
    }
}

/// An authenticated request principal. Bearing this value means transport and revocation were
/// checked against both the pre-tenant lookup and the tenant-scoped session row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Principal {
    pub tenant_id: TenantId,
    pub user_id: UserId,
    pub session_id: SessionId,
    pub transport: AuthTransport,
}

impl Principal {
    /// The narrower identity background work needs: tenant and user, nothing session-shaped.
    /// A job builds this from its `(tenant_id, principal_id)` row — never from a request.
    #[must_use]
    pub const fn actor(&self) -> ActorRef {
        ActorRef {
            tenant_id: self.tenant_id,
            user_id: self.user_id,
        }
    }

    /// The background principal for a claimed job: no session exists, so the session id is the
    /// nil sentinel every no-session path already uses, and the transport says so. Only job
    /// handlers build this, from the job row's tenant and principal.
    #[must_use]
    pub fn background(actor: ActorRef) -> Self {
        Self {
            tenant_id: actor.tenant_id,
            user_id: actor.user_id,
            session_id: SessionId::from_uuid(Uuid::nil()),
            transport: AuthTransport::Background,
        }
    }
}

/// Tenant + user without a session: the identity a claimed job carries. Functions that run
/// inside a job (retrieval, the agentic loop) take this instead of [`Principal`], so their
/// callers cannot smuggle in a live session the job never had; handlers re-check membership and
/// authorization inside a fresh tenant transaction before using it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActorRef {
    pub tenant_id: TenantId,
    pub user_id: UserId,
}

impl ActorRef {
    #[must_use]
    pub const fn new(tenant_id: TenantId, user_id: UserId) -> Self {
        Self {
            tenant_id,
            user_id,
        }
    }
}

/// The short-lived access token plus the rotating refresh token returned to a client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TokenPair {
    pub session_id: SessionId,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(FromRow)]
struct SessionRow {
    transport: String,
    refresh_hash: Option<Vec<u8>>,
    refresh_expires_at: Option<DateTime<Utc>>,
    refresh_generation: i32,
    prev_refresh_hash: Option<Vec<u8>>,
    prev_valid_until: Option<DateTime<Utc>>,
    family_revoked_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct MobileCodeRow {
    tenant_id: Uuid,
    user_id: Uuid,
    code_challenge: String,
    redirect_uri: String,
    device_label: String,
    expires_at: DateTime<Utc>,
    consumed_at: Option<DateTime<Utc>>,
}

struct NewSession<'a> {
    session_id: SessionId,
    tenant_id: TenantId,
    user_id: UserId,
    transport: &'a str,
    client_kind: &'a str,
    device_label: &'a str,
    access_hash: &'a [u8],
    access_expires_at: DateTime<Utc>,
    refresh_hash: Option<&'a [u8]>,
    refresh_expires_at: Option<DateTime<Utc>>,
}

/// Stateless service; all state lives in PostgreSQL and the narrow lookup functions.
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionService;

impl SessionService {
    /// Creates a cookie-only session and returns its raw `__Host-` token to be set by the HTTP layer.
    ///
    /// # Errors
    /// Returns [`AuthError::Db`] on database failure.
    #[instrument(skip_all, fields(tenant_id = %tenant_id))]
    pub async fn issue_cookie_session(
        pool: &DbPool,
        tenant_id: TenantId,
        user_id: UserId,
        device_label: &str,
    ) -> Result<(SessionId, String), AuthError> {
        let session_id = SessionId::new();
        let raw_cookie = tokens::new_opaque_token(tokens::COOKIE_PREFIX);
        let access_hash = tokens::hash_token(&raw_cookie);
        let expires_at = Utc::now() + COOKIE_TTL;
        let new_session = NewSession {
            session_id,
            tenant_id,
            user_id,
            transport: AuthTransport::Cookie.as_str(),
            client_kind: ClientKind::Web.as_str(),
            device_label,
            access_hash: &access_hash,
            access_expires_at: expires_at,
            refresh_hash: None,
            refresh_expires_at: None,
        };
        insert_session(pool, new_session).await?;
        pool.register_session_token(
            &access_hash,
            tenant_id,
            user_id,
            session_id,
            AuthTransport::Cookie.as_str(),
            "access",
            expires_at,
        )
        .await?;
        Ok((session_id, raw_cookie))
    }

    /// Creates a rotating bearer session family for web, mobile, or CLI clients.
    ///
    /// # Errors
    /// Returns [`AuthError::Db`] on database failure.
    #[instrument(skip_all, fields(tenant_id = %tenant_id))]
    pub async fn issue_bearer_session(
        pool: &DbPool,
        tenant_id: TenantId,
        user_id: UserId,
        client_kind: ClientKind,
        device_label: &str,
    ) -> Result<TokenPair, AuthError> {
        let session_id = SessionId::new();
        let now = Utc::now();
        let access_token = tokens::new_opaque_token(tokens::ACCESS_PREFIX);
        let refresh_token = tokens::new_opaque_token(tokens::REFRESH_PREFIX);
        let access_hash = tokens::hash_token(&access_token);
        let refresh_hash = tokens::hash_token(&refresh_token);
        let access_expires = now + ACCESS_TTL;
        let refresh_expires = now + REFRESH_TTL;
        let new_session = NewSession {
            session_id,
            tenant_id,
            user_id,
            transport: AuthTransport::Bearer.as_str(),
            client_kind: client_kind.as_str(),
            device_label,
            access_hash: &access_hash,
            access_expires_at: access_expires,
            refresh_hash: Some(&refresh_hash),
            refresh_expires_at: Some(refresh_expires),
        };
        insert_session(pool, new_session).await?;
        register_bearer_pair(
            pool,
            tenant_id,
            user_id,
            session_id,
            &access_hash,
            access_expires,
            &refresh_hash,
            refresh_expires,
        )
        .await?;
        Ok(TokenPair {
            session_id,
            access_token,
            refresh_token,
            expires_at: access_expires,
        })
    }

    /// Authenticates an `rsc_` cookie. A refresh token or bearer token can never reach this path.
    ///
    /// # Errors
    /// Returns [`AuthError::InvalidToken`] for any wrong-prefix, wrong-kind, expired, or revoked token.
    #[instrument(skip_all)]
    pub async fn authenticate_cookie(
        pool: &DbPool,
        raw_cookie: &str,
    ) -> Result<Principal, AuthError> {
        tokens::require_prefix(raw_cookie, tokens::COOKIE_PREFIX)?;
        let hash = tokens::hash_token(raw_cookie);
        let (tenant_id, user_id, session_id) = pool
            .lookup_session_token(&hash, AuthTransport::Cookie.as_str(), "access")
            .await?
            .ok_or(AuthError::InvalidToken)?;
        let mut tx = pool.begin_tenant(tenant_id, Some(user_id)).await?;
        let (transport, expires_at, revoked): (String, DateTime<Utc>, Option<DateTime<Utc>>) =
            sqlx::query_as(
                "SELECT s.transport, s.access_expires_at, s.family_revoked_at \
                 FROM user_sessions s \
                 JOIN tenant_memberships m \
                   ON m.tenant_id = s.tenant_id AND m.user_id = s.user_id \
                  AND m.status = 'active' \
                 WHERE s.id = $1",
            )
            .bind(session_id.as_uuid())
            .fetch_optional(tx.conn())
            .await?
            .ok_or(AuthError::InvalidToken)?;
        if transport != AuthTransport::Cookie.as_str()
            || revoked.is_some()
            || expires_at <= Utc::now()
        {
            return Err(AuthError::InvalidToken);
        }
        tx.commit().await?;
        Ok(Principal {
            tenant_id,
            user_id,
            session_id,
            transport: AuthTransport::Cookie,
        })
    }

    /// Authenticates an `rsa_` access token. `rsr_` and `rsc_` tokens are rejected by prefix and
    /// by the strict transport/kind lookup, so token-type confusion is impossible.
    ///
    /// # Errors
    /// Returns [`AuthError::InvalidToken`] for any wrong-prefix, wrong-kind, expired, or revoked token.
    #[instrument(skip_all)]
    pub async fn authenticate_bearer(
        pool: &DbPool,
        raw_access: &str,
    ) -> Result<Principal, AuthError> {
        tokens::require_prefix(raw_access, tokens::ACCESS_PREFIX)?;
        let hash = tokens::hash_token(raw_access);
        let (tenant_id, user_id, session_id) = pool
            .lookup_session_token(&hash, AuthTransport::Bearer.as_str(), "access")
            .await?
            .ok_or(AuthError::InvalidToken)?;
        let mut tx = pool.begin_tenant(tenant_id, Some(user_id)).await?;
        let (transport, expires_at, revoked): (String, DateTime<Utc>, Option<DateTime<Utc>>) =
            sqlx::query_as(
                "SELECT s.transport, s.access_expires_at, s.family_revoked_at \
                 FROM user_sessions s \
                 JOIN tenant_memberships m \
                   ON m.tenant_id = s.tenant_id AND m.user_id = s.user_id \
                  AND m.status = 'active' \
                 WHERE s.id = $1",
            )
            .bind(session_id.as_uuid())
            .fetch_optional(tx.conn())
            .await?
            .ok_or(AuthError::InvalidToken)?;
        // Earlier access tokens stay usable until their own lookup expires: multi-pod replicas
        // cannot share in-memory rotation state, and access tokens have a hard 15-minute TTL.
        if transport != AuthTransport::Bearer.as_str()
            || revoked.is_some()
            || expires_at <= Utc::now()
        {
            return Err(AuthError::InvalidToken);
        }
        tx.commit().await?;
        Ok(Principal {
            tenant_id,
            user_id,
            session_id,
            transport: AuthTransport::Bearer,
        })
    }

    /// Rotates a refresh token. Concurrent callers presenting the just-superseded token enter the
    /// 30-second grace window and receive a fresh access token without revoking the family.
    ///
    /// # Errors
    /// Returns [`AuthError::SessionRevoked`] on stale-token reuse, [`AuthError::InvalidToken`] on
    /// unknown tokens, or [`AuthError::Db`] on database failure.
    #[instrument(skip_all)]
    pub async fn rotate_refresh_token(
        pool: &DbPool,
        raw_refresh: &str,
    ) -> Result<TokenPair, AuthError> {
        tokens::require_prefix(raw_refresh, tokens::REFRESH_PREFIX)?;
        let hash = tokens::hash_token(raw_refresh);
        let (tenant_id, user_id, session_id) = pool
            .lookup_session_token(&hash, AuthTransport::Bearer.as_str(), "refresh")
            .await?
            .ok_or(AuthError::InvalidToken)?;
        let mut tx = pool.begin_tenant(tenant_id, Some(user_id)).await?;
        let row: SessionRow = sqlx::query_as(
            "SELECT s.transport, s.refresh_hash, s.refresh_expires_at, \
                    s.refresh_generation, s.prev_refresh_hash, s.prev_valid_until, s.family_revoked_at \
             FROM user_sessions s \
             JOIN tenant_memberships m \
               ON m.tenant_id = s.tenant_id AND m.user_id = s.user_id \
              AND m.status = 'active' \
             WHERE s.id = $1 FOR UPDATE OF s",
        )
        .bind(session_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .ok_or(AuthError::InvalidToken)?;

        if row.family_revoked_at.is_some() {
            return Err(AuthError::SessionRevoked);
        }
        if row.transport != AuthTransport::Bearer.as_str() {
            return Err(AuthError::InvalidToken);
        }
        let now = Utc::now();

        if row.refresh_hash.as_deref() == Some(hash.as_slice()) {
            if row.refresh_expires_at.is_some_and(|expires| expires <= now) {
                return Err(AuthError::InvalidToken);
            }
            return rotate_family(pool, tx, tenant_id, user_id, session_id, hash, now).await;
        }

        // A still-valid previous token is an idempotent concurrent retry, not an attack.
        if row.prev_refresh_hash.as_deref() == Some(hash.as_slice())
            && row.prev_valid_until.is_some_and(|until| now <= until)
        {
            return grace_refresh(pool, tx, tenant_id, user_id, session_id, raw_refresh, now).await;
        }

        // Anything older (or a previous token past its grace) means replay: kill the family.
        sqlx::query(
            "UPDATE user_sessions SET family_revoked_at = $1, updated_at = $1 WHERE id = $2",
        )
        .bind(now)
        .bind(session_id.as_uuid())
        .execute(tx.conn())
        .await?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(user_id),
                action: "auth.refresh_reuse_detected".to_owned(),
                resource_kind: "session".to_owned(),
                resource_id: Some(session_id.as_uuid()),
                outcome: AuditOutcome::Denied,
                ip_addr: None,
                request_id: format!("refresh-reuse-{session_id}"),
                metadata: serde_json::json!({ "generation": row.refresh_generation }),
            },
        )
        .await?;
        tx.commit().await?;
        pool.revoke_session_lookups(session_id).await?;
        Err(AuthError::SessionRevoked)
    }

    /// Offboards a user inside a tenant: marks membership `'offboarded'`, bumps `authz_epoch`,
    /// revokes every active session family, and purges all pre-tenant session lookups.
    ///
    /// # Errors
    /// Returns [`AuthError::Db`] or [`AuthError::Sql`] on database failure.
    #[instrument(skip_all, fields(tenant_id = %tenant_id, user_id = %user_id))]
    pub async fn offboard_user(
        pool: &DbPool,
        tenant_id: TenantId,
        user_id: UserId,
    ) -> Result<usize, AuthError> {
        let now = Utc::now();
        let mut tx = pool.begin_tenant(tenant_id, Some(user_id)).await?;
        sqlx::query(
            "UPDATE tenant_memberships \
             SET status = 'offboarded', authz_epoch = authz_epoch + 1, updated_at = $1 \
             WHERE tenant_id = $2 AND user_id = $3",
        )
        .bind(now)
        .bind(tenant_id.as_uuid())
        .bind(user_id.as_uuid())
        .execute(tx.conn())
        .await?;
        let revoked_ids: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE user_sessions \
             SET family_revoked_at = COALESCE(family_revoked_at, $1), updated_at = $1 \
             WHERE tenant_id = $2 AND user_id = $3 \
             RETURNING id",
        )
        .bind(now)
        .bind(tenant_id.as_uuid())
        .bind(user_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        for sid in &revoked_ids {
            pool.revoke_session_lookups(SessionId::from_uuid(*sid))
                .await?;
        }
        Ok(revoked_ids.len())
    }

    /// Creates a 60-second single-use mobile PKCE authorization code bound to a redirect URI.
    ///
    /// # Errors
    /// Returns [`AuthError::Db`] on database failure.
    #[instrument(skip_all, fields(tenant_id = %tenant_id))]
    pub async fn create_mobile_pkce_code(
        pool: &DbPool,
        tenant_id: TenantId,
        user_id: UserId,
        code_challenge: &str,
        redirect_uri: &str,
        device_label: &str,
    ) -> Result<String, AuthError> {
        if code_challenge.is_empty() || redirect_uri.is_empty() {
            return Err(AuthError::InvalidCode);
        }
        let raw_code = tokens::new_opaque_token(tokens::PKCE_CODE_PREFIX);
        let code_hash = tokens::hash_token(&raw_code);
        let now = Utc::now();
        sqlx::query(
            "INSERT INTO mobile_auth_codes \
                (code_hash, tenant_id, user_id, code_challenge, redirect_uri, device_label, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(code_hash.as_slice())
        .bind(tenant_id.as_uuid())
        .bind(user_id.as_uuid())
        .bind(code_challenge)
        .bind(redirect_uri)
        .bind(device_label)
        .bind(now + PKCE_CODE_TTL)
        .execute(pool.raw_pool())
        .await?;
        Ok(raw_code)
    }

    /// Atomically consumes an `rpc_` code, verifies S256 PKCE and the exact redirect URI, then
    /// issues the bearer session. A replayed or wrong-verifier code cannot be exchanged.
    ///
    /// # Errors
    /// Returns [`AuthError::InvalidCode`] for consumed, expired, mismatched, or malformed codes.
    #[instrument(skip_all)]
    pub async fn exchange_mobile_pkce_code(
        pool: &DbPool,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<TokenPair, AuthError> {
        tokens::require_prefix(code, tokens::PKCE_CODE_PREFIX)?;
        let code_hash = tokens::hash_token(code);
        let row: MobileCodeRow = sqlx::query_as(
            "SELECT tenant_id, user_id, code_challenge, redirect_uri, device_label, expires_at, consumed_at \
             FROM mobile_auth_codes WHERE code_hash = $1",
        )
        .bind(code_hash.as_slice())
        .fetch_optional(pool.raw_pool())
        .await?
        .ok_or(AuthError::InvalidCode)?;
        if row.consumed_at.is_some()
            || row.expires_at <= Utc::now()
            || !bool::from(row.redirect_uri.as_bytes().ct_eq(redirect_uri.as_bytes()))
            || !tokens::verify_pkce(verifier, &row.code_challenge)
        {
            return Err(AuthError::InvalidCode);
        }

        // Single-use under concurrency: only the UPDATE that wins this predicate proceeds.
        let consumed = sqlx::query(
            "UPDATE mobile_auth_codes SET consumed_at = now() \
             WHERE code_hash = $1 AND consumed_at IS NULL AND expires_at > now()",
        )
        .bind(code_hash.as_slice())
        .execute(pool.raw_pool())
        .await?;
        if consumed.rows_affected() != 1 {
            return Err(AuthError::InvalidCode);
        }

        Self::issue_bearer_session(
            pool,
            TenantId::from_uuid(row.tenant_id),
            UserId::from_uuid(row.user_id),
            ClientKind::Mobile,
            &row.device_label,
        )
        .await
    }
}

async fn insert_session(pool: &DbPool, new: NewSession<'_>) -> Result<(), AuthError> {
    let mut tx = pool.begin_tenant(new.tenant_id, Some(new.user_id)).await?;
    sqlx::query(
        "INSERT INTO user_sessions \
            (id, tenant_id, user_id, transport, client_kind, device_label, \
             access_hash, access_expires_at, refresh_hash, refresh_expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(new.session_id.as_uuid())
    .bind(new.tenant_id.as_uuid())
    .bind(new.user_id.as_uuid())
    .bind(new.transport)
    .bind(new.client_kind)
    .bind(new.device_label)
    .bind(new.access_hash)
    .bind(new.access_expires_at)
    .bind(new.refresh_hash)
    .bind(new.refresh_expires_at)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "registers the exact SECURITY DEFINER pair signature"
)]
async fn register_bearer_pair(
    pool: &DbPool,
    tenant_id: TenantId,
    user_id: UserId,
    session_id: SessionId,
    access_hash: &[u8; 32],
    access_expires: DateTime<Utc>,
    refresh_hash: &[u8; 32],
    refresh_expires: DateTime<Utc>,
) -> Result<(), AuthError> {
    pool.register_session_token(
        access_hash,
        tenant_id,
        user_id,
        session_id,
        AuthTransport::Bearer.as_str(),
        "access",
        access_expires,
    )
    .await?;
    pool.register_session_token(
        refresh_hash,
        tenant_id,
        user_id,
        session_id,
        AuthTransport::Bearer.as_str(),
        "refresh",
        refresh_expires,
    )
    .await?;
    Ok(())
}

async fn rotate_family(
    pool: &DbPool,
    mut tx: TenantTx<'_>,
    tenant_id: TenantId,
    user_id: UserId,
    session_id: SessionId,
    presented_hash: [u8; 32],
    now: DateTime<Utc>,
) -> Result<TokenPair, AuthError> {
    let access_token = tokens::new_opaque_token(tokens::ACCESS_PREFIX);
    let refresh_token = tokens::new_opaque_token(tokens::REFRESH_PREFIX);
    let access_hash = tokens::hash_token(&access_token);
    let refresh_hash = tokens::hash_token(&refresh_token);
    let access_expires = now + ACCESS_TTL;
    let refresh_expires = now + REFRESH_TTL;
    sqlx::query(
        "UPDATE user_sessions SET access_hash = $1, access_expires_at = $2, \
            refresh_hash = $3, refresh_expires_at = $4, refresh_generation = refresh_generation + 1, \
            prev_refresh_hash = $5, prev_valid_until = $6, updated_at = $7 WHERE id = $8",
    )
    .bind(access_hash.as_slice())
    .bind(access_expires)
    .bind(refresh_hash.as_slice())
    .bind(refresh_expires)
    .bind(presented_hash.as_slice())
    .bind(now + REFRESH_GRACE)
    .bind(now)
    .bind(session_id.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    register_bearer_pair(
        pool,
        tenant_id,
        user_id,
        session_id,
        &access_hash,
        access_expires,
        &refresh_hash,
        refresh_expires,
    )
    .await?;
    Ok(TokenPair {
        session_id,
        access_token,
        refresh_token,
        expires_at: access_expires,
    })
}

async fn grace_refresh(
    pool: &DbPool,
    mut tx: TenantTx<'_>,
    tenant_id: TenantId,
    user_id: UserId,
    session_id: SessionId,
    raw_refresh: &str,
    now: DateTime<Utc>,
) -> Result<TokenPair, AuthError> {
    let access_token = tokens::new_opaque_token(tokens::ACCESS_PREFIX);
    let access_hash = tokens::hash_token(&access_token);
    let access_expires = now + ACCESS_TTL;
    sqlx::query(
        "UPDATE user_sessions SET access_hash = $1, access_expires_at = $2, updated_at = $3 \
         WHERE id = $4",
    )
    .bind(access_hash.as_slice())
    .bind(access_expires)
    .bind(now)
    .bind(session_id.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    pool.register_session_token(
        &access_hash,
        tenant_id,
        user_id,
        session_id,
        AuthTransport::Bearer.as_str(),
        "access",
        access_expires,
    )
    .await?;
    // The client already holds the current refresh token; returning the one it retried with
    // keeps the retry idempotent without rotating the family a second time.
    Ok(TokenPair {
        session_id,
        access_token,
        refresh_token: raw_refresh.to_owned(),
        expires_at: access_expires,
    })
}
