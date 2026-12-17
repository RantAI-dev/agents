//! Motion proposal recovery on the maintenance role: stale claims are re-run or failed, live claims
//! are left alone, and the worker can read the tenant policy and version rows generation needs.

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_worker::motion::{
    PROPOSAL_ATTEMPT_CAP, ProposalLlmConfig, proposal_tenants, sweep_motion_proposals_tenant,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{BoxError, enter_motion_enabled_test, seed_tenant, test_urls};

fn scene() -> Value {
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [{
                "id": "dot", "type": "shape", "name": "Dot", "z": 1,
                "inFrame": 0, "outFrameExclusive": 90, "box": [900, 500, 120, 120],
                "shape": "ellipse", "fill": "#ff8a00"
            }]
        }]
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

struct Fx {
    app: DbPool,
    maint: DbPool,
    tenant: TenantId,
    user: UserId,
}

#[derive(Debug, sqlx::FromRow)]
struct ProposalRow {
    state: String,
    attempts: i32,
    claimed_at: Option<DateTime<Utc>>,
    error_code: Option<String>,
    diagnostics_json: Value,
}

impl Fx {
    async fn new(suffix: &str) -> Result<Option<Self>, BoxError> {
        if !enter_motion_enabled_test().await? {
            return Ok(None);
        }
        let Some((migrator_url, app_url, maint_url)) = test_urls()? else {
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let app = DbPool::connect(&app_url, 6).await?;
        let maint = DbPool::connect(&maint_url, 6).await?;
        let tenant = TenantId::new();
        let user = UserId::new();
        seed_tenant(&app, tenant, user, suffix).await?;
        let mut role_tx = migrator.begin_tenant(tenant, Some(user)).await?;
        let role_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
             VALUES ($1, $2, 'admin', 'Admin', ARRAY['*'])",
        )
        .bind(role_id)
        .bind(tenant.as_uuid())
        .execute(role_tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .bind(role_id)
        .execute(role_tx.conn())
        .await?;
        role_tx.commit().await?;
        Ok(Some(Self {
            app,
            maint,
            tenant,
            user,
        }))
    }

    async fn create_prism(&self, body: &Value) -> Result<Uuid, BoxError> {
        let prism_id = Uuid::now_v7();
        let body_text = body.to_string();
        let content_sha = sha256_hex(body_text.as_bytes());
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "INSERT INTO prisms \
               (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
             VALUES ($1, $2, $3, 'motion', 'Proposal Recovery', 1, now(), now())",
        )
        .bind(prism_id)
        .bind(self.tenant.as_uuid())
        .bind(self.user.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO resource_grants \
               (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, \
                access_level) \
             VALUES ($1, $2, 'prism', $3, 'user', $4, 'admin')",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(self.user.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
                body_content, design_snapshot_json, entry_file, language, saved_by_person, \
                validation_status, origin) \
             VALUES ($1, $2, $3, 1, $4, $5, $6, NULL, 'motion.json', 'json', true, 'ok', 'person')",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(format!(
            "tenants/{}/prisms/{prism_id}/versions/1/manifest.json",
            self.tenant
        ))
        .bind(&content_sha)
        .bind(&body_text)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(prism_id)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one parameter per seeded proposal state column under test"
    )]
    async fn seed_proposal(
        &self,
        prism_id: Uuid,
        state: &str,
        attempts: i32,
        claimed_at: Option<DateTime<Utc>>,
        updated_at: DateTime<Utc>,
    ) -> Result<Uuid, BoxError> {
        let proposal_id = Uuid::now_v7();
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "INSERT INTO prism_motion_proposals \
               (id, tenant_id, prism_id, base_version, owner_user_id, state, scope, \
                selected_threads_json, context_json, model, attempts, claimed_at, \
                expires_at, created_at, updated_at) \
             VALUES ($1, $2, $3, 1, $4, $5, 'target_in_scene', '[]'::jsonb, \
                     '{}'::jsonb, 'stub-model', $6, $7, \
                     now() + INTERVAL '24 hours', $8, $8)",
        )
        .bind(proposal_id)
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(self.user.as_uuid())
        .bind(state)
        .bind(attempts)
        .bind(claimed_at)
        .bind(updated_at)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(proposal_id)
    }

    async fn load(&self, proposal_id: Uuid) -> Result<ProposalRow, BoxError> {
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        let row = sqlx::query_as(
            "SELECT state, attempts, claimed_at, error_code, diagnostics_json \
             FROM prism_motion_proposals WHERE tenant_id = $1 AND id = $2",
        )
        .bind(self.tenant.as_uuid())
        .bind(proposal_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(row)
    }
}

#[tokio::test]
async fn maintenance_sweep_reclaims_stale_proposal_and_leaves_fresh_claim() -> Result<(), BoxError>
{
    let Some(fx) = Fx::new("proposal-maint").await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism(&scene()).await?;
    let old = Utc::now() - Duration::minutes(10);
    let stale_id = fx
        .seed_proposal(prism_id, "generating", 1, Some(old), old)
        .await?;
    let fresh_at = Utc::now();
    let fresh_id = fx
        .seed_proposal(prism_id, "generating", 1, Some(fresh_at), fresh_at)
        .await?;

    // No model endpoint is configured, so the reclaimed attempt settles as a safe retriable
    // failure. Reaching that write proves the maintenance role can read the version and policy
    // and fence its own claim.
    let config = ProposalLlmConfig::default();
    let report = sweep_motion_proposals_tenant(&fx.maint, &config, fx.tenant, 50).await?;
    assert_eq!(report.failed, 1, "{report:?}");
    assert_eq!(report.recovered, 0, "{report:?}");
    let stale = fx.load(stale_id).await?;
    assert_eq!(stale.state, "failed");
    assert_eq!(stale.attempts, 2);
    assert_eq!(stale.error_code.as_deref(), Some("unavailable"));
    let diagnostics: Vec<String> = serde_json::from_value(stale.diagnostics_json)?;
    assert!(!diagnostics.is_empty(), "missing safe diagnostics");

    let live = fx.load(fresh_id).await?;
    assert_eq!(live.state, "generating");
    assert_eq!(live.attempts, 1);
    assert_eq!(
        live.claimed_at.map(|at| at.timestamp_millis()),
        Some(fresh_at.timestamp_millis()),
        "live claim timestamp changed"
    );

    // An exhausted stale claim is failed without another attempt.
    let exhausted_id = fx
        .seed_proposal(prism_id, "generating", PROPOSAL_ATTEMPT_CAP, Some(old), old)
        .await?;
    let report = sweep_motion_proposals_tenant(&fx.maint, &config, fx.tenant, 50).await?;
    assert_eq!(report.failed, 1, "{report:?}");
    let exhausted = fx.load(exhausted_id).await?;
    assert_eq!(exhausted.state, "failed");
    assert_eq!(exhausted.attempts, PROPOSAL_ATTEMPT_CAP);
    assert_eq!(exhausted.error_code.as_deref(), Some("unavailable"));
    assert_eq!(fx.load(fresh_id).await?.state, "generating");
    Ok(())
}

#[tokio::test]
async fn proposal_sweep_due_tenants_only_returns_tenants_with_due_work() -> Result<(), BoxError> {
    let Some(due) = Fx::new("due-proposal").await? else {
        return Ok(());
    };
    let Some(live) = Fx::new("due-proposal-live").await? else {
        return Ok(());
    };
    let Some(future) = Fx::new("due-proposal-future").await? else {
        return Ok(());
    };
    let Some(idle) = Fx::new("due-proposal-idle").await? else {
        return Ok(());
    };
    let old = Utc::now() - Duration::minutes(10);
    let now = Utc::now();

    let due_prism = due.create_prism(&scene()).await?;
    due.seed_proposal(due_prism, "generating", 1, Some(old), old)
        .await?;

    let live_prism = live.create_prism(&scene()).await?;
    live.seed_proposal(live_prism, "generating", 1, Some(now), now)
        .await?;

    // Queued work is only due after its retry/lease window, not immediately.
    let future_prism = future.create_prism(&scene()).await?;
    future
        .seed_proposal(future_prism, "queued", 0, None, now)
        .await?;

    let tenants = proposal_tenants(&due.maint).await?;
    assert!(
        tenants.contains(&due.tenant),
        "due tenant missing: {tenants:?}"
    );
    assert!(
        !tenants.contains(&live.tenant),
        "live lease tenant was returned: {tenants:?}"
    );
    assert!(
        !tenants.contains(&future.tenant),
        "not-yet-due queued tenant was returned: {tenants:?}"
    );
    assert!(
        !tenants.contains(&idle.tenant),
        "idle tenant was returned: {tenants:?}"
    );
    Ok(())
}
