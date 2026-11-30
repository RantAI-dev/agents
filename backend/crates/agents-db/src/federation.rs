//! Pre-tenant browser federation lookups and atomic provisioning.
//!
//! Every function here is a thin binding over a `SECURITY DEFINER` SQL helper owned by
//! `rantai_migrator`. `rantai_app` has no direct table access to `oauth_states`,
//! `social_identities`, or `personal_workspaces`, so a caller can never read or forge another
//! user's federated identity by touching a table.

use agents_kernel::{TenantId, UserId};
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::{DbError, DbPool};

type ConsumedStateRow = (
    Option<Uuid>,
    Option<Uuid>,
    Option<String>,
    Option<String>,
    String,
    String,
    Option<String>,
    Option<String>,
);

/// One row of OAuth/OIDC attempt state, stored pre-tenant and bound to a browser cookie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewOAuthState {
    pub state_hash: Vec<u8>,
    pub binding_hash: Vec<u8>,
    pub flow: String,
    pub provider: String,
    pub tenant_id: Option<TenantId>,
    pub provider_id: Option<Uuid>,
    pub expected_issuer: Option<String>,
    pub expected_client_id: Option<String>,
    pub callback_uri: String,
    pub return_route: String,
    pub nonce: Option<String>,
    pub pkce_verifier: Option<String>,
    pub expires_at: DateTime<Utc>,
}

/// The values recovered from a successfully consumed state row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthStateRow {
    pub tenant_id: Option<TenantId>,
    pub provider_id: Option<Uuid>,
    pub expected_issuer: Option<String>,
    pub expected_client_id: Option<String>,
    pub callback_uri: String,
    pub return_route: String,
    pub nonce: Option<String>,
    pub pkce_verifier: Option<String>,
}

/// A social identity resolved through its immutable `(provider, issuer, subject)` key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocialIdentityRow {
    pub user_id: UserId,
    pub display_name: String,
    pub personal_tenant_id: Option<TenantId>,
    pub membership_status: Option<String>,
}

/// Outcome of an idempotent social provisioning attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionedSocialUser {
    pub status: String,
    pub user_id: Option<UserId>,
    pub tenant_id: Option<TenantId>,
    pub display_name: Option<String>,
}

/// Input to the enterprise OIDC resolution helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnterpriseLoginInput<'a> {
    pub tenant_id: TenantId,
    pub provider_id: Uuid,
    pub issuer: &'a str,
    pub subject: &'a str,
    pub email: Option<&'a str>,
    pub email_verified: bool,
    pub display_name: Option<&'a str>,
}

/// Outcome of an enterprise OIDC sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnterpriseLogin {
    pub status: String,
    pub user_id: Option<UserId>,
    pub display_name: Option<String>,
}

impl DbPool {
    /// Stores a single-use OAuth state row and purges long-dead rows.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on database error.
    pub async fn create_oauth_state(&self, state: &NewOAuthState) -> Result<(), DbError> {
        sqlx::query(
            "SELECT create_oauth_state($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(&state.state_hash)
        .bind(&state.binding_hash)
        .bind(&state.flow)
        .bind(&state.provider)
        .bind(state.tenant_id.map(TenantId::as_uuid))
        .bind(state.provider_id)
        .bind(state.expected_issuer.as_deref())
        .bind(state.expected_client_id.as_deref())
        .bind(&state.callback_uri)
        .bind(&state.return_route)
        .bind(state.nonce.as_deref())
        .bind(state.pkce_verifier.as_deref())
        .bind(state.expires_at)
        .execute(self.raw_pool())
        .await?;
        Ok(())
    }

    /// Atomically consumes a state row matching the browser binding, provider, and flow.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on database error.
    pub async fn consume_oauth_state(
        &self,
        state_hash: &[u8],
        binding_hash: &[u8],
        provider: &str,
        flow: &str,
    ) -> Result<Option<OAuthStateRow>, DbError> {
        let row: Option<ConsumedStateRow> = sqlx::query_as(
            "SELECT tenant_id, provider_id, expected_issuer, expected_client_id, \
                            callback_uri, return_route, nonce, pkce_verifier \
                            FROM consume_oauth_state($1, $2, $3, $4)",
        )
        .bind(state_hash)
        .bind(binding_hash)
        .bind(provider)
        .bind(flow)
        .fetch_optional(self.raw_pool())
        .await?;
        Ok(row.map(
            |(
                tenant_id,
                provider_id,
                expected_issuer,
                expected_client_id,
                callback_uri,
                return_route,
                nonce,
                pkce_verifier,
            )| OAuthStateRow {
                tenant_id: tenant_id.map(TenantId::from_uuid),
                provider_id,
                expected_issuer,
                expected_client_id,
                callback_uri,
                return_route,
                nonce,
                pkce_verifier,
            },
        ))
    }

    /// Looks up a social identity by its immutable provider key.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on database error.
    pub async fn lookup_social_identity(
        &self,
        provider: &str,
        issuer: &str,
        subject: &str,
    ) -> Result<Option<SocialIdentityRow>, DbError> {
        let row: Option<(Uuid, String, Option<Uuid>, Option<String>)> = sqlx::query_as(
            "SELECT user_id, display_name, personal_tenant_id, membership_status \
                            FROM lookup_social_identity($1, $2, $3)",
        )
        .bind(provider)
        .bind(issuer)
        .bind(subject)
        .fetch_optional(self.raw_pool())
        .await?;
        Ok(row.map(
            |(user_id, display_name, personal_tenant_id, membership_status)| SocialIdentityRow {
                user_id: UserId::from_uuid(user_id),
                display_name,
                personal_tenant_id: personal_tenant_id.map(TenantId::from_uuid),
                membership_status,
            },
        ))
    }

    /// Provisions a brand-new social user plus a dedicated personal workspace, atomically.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on database error.
    pub async fn provision_social_user(
        &self,
        provider: &str,
        issuer: &str,
        subject: &str,
        email: Option<&str>,
        display_name: Option<&str>,
        is_private_relay: bool,
    ) -> Result<ProvisionedSocialUser, DbError> {
        let (status, user_id, tenant_id, display_name): (
            String,
            Option<Uuid>,
            Option<Uuid>,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT status, user_id, tenant_id, display_name \
                 FROM provision_social_user_atomic($1, $2, $3, $4, $5, $6)",
        )
        .bind(provider)
        .bind(issuer)
        .bind(subject)
        .bind(email)
        .bind(display_name)
        .bind(is_private_relay)
        .fetch_one(self.raw_pool())
        .await?;
        Ok(ProvisionedSocialUser {
            status,
            user_id: user_id.map(UserId::from_uuid),
            tenant_id: tenant_id.map(TenantId::from_uuid),
            display_name,
        })
    }

    /// Reads the tenant's enterprise-SSO enforcement policy.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on database error.
    pub async fn lookup_tenant_auth_policy(
        &self,
        tenant_id: TenantId,
    ) -> Result<(bool, bool), DbError> {
        let row: Option<(bool, bool)> = sqlx::query_as(
            "SELECT require_enterprise_sso, enterprise_sso_jit_enabled \
                            FROM lookup_tenant_auth_policy($1)",
        )
        .bind(tenant_id.as_uuid())
        .fetch_optional(self.raw_pool())
        .await?;
        Ok(row.unwrap_or((false, false)))
    }

    /// Resolves an enterprise OIDC login (existing identity or gated JIT provisioning).
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on database error.
    pub async fn resolve_enterprise_oidc_login(
        &self,
        input: &EnterpriseLoginInput<'_>,
    ) -> Result<EnterpriseLogin, DbError> {
        let (status, user_id, display_name): (String, Option<Uuid>, Option<String>) =
            sqlx::query_as(
                "SELECT status, user_id, display_name FROM resolve_enterprise_oidc_login(\
                 $1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(input.tenant_id.as_uuid())
            .bind(input.provider_id)
            .bind(input.issuer)
            .bind(input.subject)
            .bind(input.email)
            .bind(input.email_verified)
            .bind(input.display_name)
            .fetch_one(self.raw_pool())
            .await?;
        Ok(EnterpriseLogin {
            status,
            user_id: user_id.map(UserId::from_uuid),
            display_name,
        })
    }

    /// Reads a provider's write-only client secret inside the tenant's RLS context.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on database error.
    pub async fn identity_provider_client_secret(
        &self,
        tenant_id: TenantId,
        provider_id: Uuid,
    ) -> Result<Option<String>, DbError> {
        let mut tx = self.begin_tenant(tenant_id, None).await?;
        let secret: Option<String> = sqlx::query_scalar(
            "SELECT client_secret_envelope->>'clientSecret' FROM identity_providers \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id.as_uuid())
        .bind(provider_id)
        .fetch_optional(tx.conn())
        .await?
        .flatten();
        tx.commit().await?;
        Ok(secret)
    }
}
