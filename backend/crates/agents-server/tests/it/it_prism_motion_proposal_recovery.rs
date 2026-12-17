//! Proposal generation claim, lease recovery, attempt cap and concurrent sweep fences (§6, §8).
use crate::motion_proposal_support::*;

use std::error::Error;

use agents_db::TenantTx;
use agents_kernel::TenantId;
use agents_worker::motion::{
    PROPOSAL_ATTEMPT_CAP, ProposalLlmConfig, sweep_motion_proposals_tenant,
};
use axum::http::{Method, StatusCode};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

fn rotation_op() -> Value {
    json!({
        "op": "replaceKeys",
        "sceneId": "reveal",
        "layerId": "can",
        "property": "rotation",
        "keys": [{"frame": 0, "value": 0, "ease": "hold"}]
    })
}

#[derive(Debug, sqlx::FromRow)]
struct SeededProposal {
    state: String,
    attempts: i32,
    claimed_at: Option<DateTime<Utc>>,
    error_code: Option<String>,
    diagnostics_json: Value,
    candidate_digest: Option<String>,
    candidate_body: Option<String>,
}

async fn seed_proposal(
    fx: &Fx,
    prism_id: Uuid,
    thread: &Value,
    state: &str,
    attempts: i32,
    claimed_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
) -> Result<Uuid, Box<dyn Error>> {
    let proposal_id = Uuid::now_v7();
    let root_id = Uuid::parse_str(
        thread
            .get("rootId")
            .and_then(Value::as_str)
            .ok_or("thread ref rootId")?,
    )?;
    let thread_revision = i32::try_from(
        thread
            .get("threadRevision")
            .and_then(Value::as_i64)
            .unwrap_or(1),
    )?;
    let placement_revision = i32::try_from(
        thread
            .get("placementRevision")
            .and_then(Value::as_i64)
            .unwrap_or(1),
    )?;
    let selected = json!([{
        "rootId": root_id,
        "threadRevision": thread_revision,
        "placementRevision": placement_revision,
        "mappingState": "exact",
        "anchor": can_anchor(),
        "note": "Keep the can upright.",
        "replies": []
    }]);
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "INSERT INTO prism_motion_proposals \
           (id, tenant_id, prism_id, base_version, owner_user_id, state, scope, \
            allow_duration_change, allow_asset_replacement, allow_reparenting, \
            selected_threads_json, context_json, model, attempts, claimed_at, \
            expires_at, created_at, updated_at) \
         VALUES ($1, $2, $3, 1, $4, $5, 'target_in_scene', false, false, false, \
                 $6, '{}'::jsonb, 'stub-model', $7, $8, \
                 now() + INTERVAL '24 hours', $9, $9)",
    )
    .bind(proposal_id)
    .bind(fx.tenant_a.as_uuid())
    .bind(prism_id)
    .bind(fx.owner.as_uuid())
    .bind(state)
    .bind(&selected)
    .bind(attempts)
    .bind(claimed_at)
    .bind(updated_at)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO prism_motion_proposal_roots \
           (tenant_id, prism_id, proposal_id, root_id, base_version, thread_revision, placement_revision) \
         VALUES ($1, $2, $3, $4, 1, $5, $6)",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .bind(root_id)
    .bind(thread_revision)
    .bind(placement_revision)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(proposal_id)
}

async fn read_proposal(
    conn: &mut sqlx::PgConnection,
    tenant: TenantId,
    proposal_id: Uuid,
) -> Result<SeededProposal, Box<dyn Error>> {
    let row = sqlx::query_as(
        "SELECT state, attempts, claimed_at, error_code, diagnostics_json, candidate_digest, \
                candidate_body \
         FROM prism_motion_proposals WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(proposal_id)
    .fetch_one(conn)
    .await?;
    Ok(row)
}

async fn load_proposal(fx: &Fx, proposal_id: Uuid) -> Result<SeededProposal, Box<dyn Error>> {
    let mut tx: TenantTx<'_> = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let row = read_proposal(tx.conn(), fx.tenant_a, proposal_id).await?;
    tx.commit().await?;
    Ok(row)
}

async fn response(fx: &Fx, prism_id: Uuid, proposal_id: Uuid) -> Result<Value, Box<dyn Error>> {
    let (status, value) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    Ok(value)
}

#[tokio::test]
async fn stale_generating_proposal_is_recovered_and_fresh_claim_is_untouched()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism_id, &can_anchor(), "Keep the can upright.")
        .await?;
    let thread = thread_ref(&root);
    let old = Utc::now() - Duration::minutes(10);

    // Positive control: a stale generating row is reclaimed and re-run to ready.
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op()],
        vec![(root.id, "addressed", "Kept the can upright.")],
    ))?;
    let stale_id = seed_proposal(&fx, prism_id, &thread, "generating", 1, Some(old), old).await?;
    let config = fx.stub.llm_config();
    let report = sweep_motion_proposals_tenant(&fx.pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(report.recovered, 1, "{report:?}");
    assert_eq!(report.failed, 0, "{report:?}");
    let recovered = load_proposal(&fx, stale_id).await?;
    assert_eq!(recovered.state, "validating");
    assert_eq!(recovered.attempts, 2);
    assert!(recovered.claimed_at > Some(old), "{recovered:?}");
    assert_eq!(recovered.error_code, None);
    let digest = recovered
        .candidate_digest
        .clone()
        .ok_or("candidate digest")?;
    let body = recovered.candidate_body.clone().ok_or("candidate body")?;
    assert_eq!(fx.stub.bodies().len(), 1, "recovery called the model once");
    fx.seed_proposal_proof(prism_id, stale_id, &digest, &body)
        .await?;
    let dto = response(&fx, prism_id, stale_id).await?;
    assert_eq!(dto.get("state").and_then(Value::as_str), Some("ready"));
    assert!(dto.get("retryAfterMs").is_some_and(Value::is_null), "{dto}");

    // Negative control: a fresh live claim is left alone and never calls the model.
    let fresh_at = Utc::now();
    let fresh_id = seed_proposal(
        &fx,
        prism_id,
        &thread,
        "generating",
        1,
        Some(fresh_at),
        fresh_at,
    )
    .await?;
    let untouched = sweep_motion_proposals_tenant(&fx.pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(untouched, Default::default());
    let live = load_proposal(&fx, fresh_id).await?;
    assert_eq!(live.state, "generating");
    assert_eq!(live.attempts, 1);
    assert_eq!(
        live.claimed_at.map(|at| at.timestamp_millis()),
        Some(fresh_at.timestamp_millis()),
        "live claim timestamp changed"
    );
    assert_eq!(
        fx.stub.bodies().len(),
        1,
        "fresh claim must not call the model"
    );
    Ok(())
}

#[tokio::test]
async fn exhausted_stale_claim_fails_with_retriable_code_and_diagnostics()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism_id, &can_anchor(), "Keep the can upright.")
        .await?;
    let thread = thread_ref(&root);
    let old = Utc::now() - Duration::minutes(10);
    let proposal_id = seed_proposal(
        &fx,
        prism_id,
        &thread,
        "generating",
        PROPOSAL_ATTEMPT_CAP,
        Some(old),
        old,
    )
    .await?;
    let config = fx.stub.llm_config();
    let report = sweep_motion_proposals_tenant(&fx.pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(report.failed, 1, "{report:?}");
    assert_eq!(report.recovered, 0, "{report:?}");
    let failed = load_proposal(&fx, proposal_id).await?;
    assert_eq!(failed.state, "failed");
    assert_eq!(failed.error_code.as_deref(), Some("unavailable"));
    let diagnostics: Vec<String> = serde_json::from_value(failed.diagnostics_json.clone())?;
    assert!(!diagnostics.is_empty(), "missing safe diagnostics");
    assert!(failed.candidate_digest.is_none());
    assert_eq!(
        fx.stub.bodies().len(),
        0,
        "exhausted row must not call the model"
    );

    // Positive control for terminal failure: another tick does nothing and keeps the row failed.
    let again = sweep_motion_proposals_tenant(&fx.pool, &config, fx.tenant_a, 50).await?;
    assert_eq!(again, Default::default());
    assert_eq!(load_proposal(&fx, proposal_id).await?.state, "failed");
    Ok(())
}

#[tokio::test]
async fn concurrent_recoveries_produce_one_result() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism_id, &can_anchor(), "Keep the can upright.")
        .await?;
    let thread = thread_ref(&root);
    let old = Utc::now() - Duration::minutes(10);
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op()],
        vec![(root.id, "addressed", "Kept the can upright.")],
    ))?;
    let proposal_id =
        seed_proposal(&fx, prism_id, &thread, "generating", 1, Some(old), old).await?;
    let config: ProposalLlmConfig = fx.stub.llm_config();
    let (first, second) = tokio::join!(
        sweep_motion_proposals_tenant(&fx.pool, &config, fx.tenant_a, 50),
        sweep_motion_proposals_tenant(&fx.pool, &config, fx.tenant_a, 50),
    );
    let first = first?;
    let second = second?;
    assert_eq!(
        first.recovered + second.recovered,
        1,
        "two concurrent recoveries produced more than one result: {first:?} {second:?}"
    );
    assert_eq!(first.failed + second.failed, 0, "{first:?} {second:?}");
    let row = load_proposal(&fx, proposal_id).await?;
    assert_eq!(row.state, "validating");
    assert_eq!(row.attempts, 2, "claim was taken twice");
    assert_eq!(
        fx.stub.bodies().len(),
        1,
        "model was called more than once for one recovery"
    );
    let digest = row.candidate_digest.clone().ok_or("candidate digest")?;
    let body = row.candidate_body.clone().ok_or("candidate body")?;
    fx.seed_proposal_proof(prism_id, proposal_id, &digest, &body)
        .await?;
    let dto = response(&fx, prism_id, proposal_id).await?;
    assert_eq!(dto.get("state").and_then(Value::as_str), Some("ready"));
    Ok(())
}

#[tokio::test]
async fn stale_runner_cannot_overwrite_a_newer_claim() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_motion_prism(&scene_multi()).await?;
    let root = fx
        .add_root(prism_id, &can_anchor(), "Keep the can upright.")
        .await?;
    let thread = thread_ref(&root);
    let old = Utc::now() - Duration::minutes(10);
    fx.stub.enqueue_delayed(
        &motion_reply(
            vec![rotation_op()],
            vec![(root.id, "addressed", "Kept the can upright.")],
        ),
        500,
    )?;
    let proposal_id =
        seed_proposal(&fx, prism_id, &thread, "generating", 1, Some(old), old).await?;
    let pool = fx.pool.clone();
    let config = fx.stub.llm_config();
    let tenant = fx.tenant_a;
    let sweep: tokio::task::JoinHandle<
        Result<agents_worker::motion::ProposalSweepReport, agents_worker::WorkerError>,
    > = tokio::spawn(
        async move { sweep_motion_proposals_tenant(&pool, &config, tenant, 50).await },
    );
    fx.stub.wait_captured(1).await?;

    // A newer runner takes over the row while the stale model call is still in flight.
    let newer_claim = Utc::now();
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query(
        "UPDATE prism_motion_proposals \
         SET attempts = 2, claimed_at = $3, updated_at = $3 \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(proposal_id)
    .bind(newer_claim)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;

    let report = sweep
        .await
        .map_err(|error| -> Box<dyn Error> { Box::new(error) })?
        .map_err(|error| -> Box<dyn Error> { Box::new(error) })?;
    assert_eq!(report.skipped, 1, "{report:?}");
    assert_eq!(report.recovered, 0, "{report:?}");
    let row = load_proposal(&fx, proposal_id).await?;
    assert_eq!(row.state, "generating");
    assert_eq!(row.attempts, 2);
    assert!(
        row.candidate_digest.is_none(),
        "stale runner wrote a candidate"
    );
    assert!(
        row.claimed_at > Some(newer_claim - Duration::seconds(1)),
        "stale runner changed the newer claim: {row:?}"
    );
    Ok(())
}
