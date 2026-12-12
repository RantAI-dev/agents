//! Live PostgreSQL 18 contract tests for the tenant AI policy (`GET`/`PATCH /v1/admin/ai-policy`).
//!
//! Proves, against the real schema and `FORCE ROW LEVEL SECURITY`:
//! - a tenant with no row is served `AiPolicy::default()` at version 0 with `updatedAt` null, and
//!   the capability flag reflects `RANTAI_GUARD_URL` only as a boolean;
//! - a PATCH round-trips the document, bumps the version, appends the history row and writes one
//!   audit event naming the old and new versions (never the document);
//! - a stale `expectedVersion` is `409`, and two concurrent saves from the same version let
//!   exactly one through;
//! - an invalid document is `400` with JSON-Pointer field errors under `/policy`, and a default
//!   agent that is not published to the whole tenant is `/policy/routing/defaultAgentId`;
//! - a member is `403`, the owner tenant's admin is `200` (positive control), and an admin of
//!   another tenant is served its own defaults while the RLS policy hides and refuses the owner's
//!   rows (both `USING` and `WITH CHECK`).
//!
//! Proof-of-failure, each guard observed RED against the bug it exists to catch:
//!
//! | mutation | observed result |
//! |---|---|
//! | `is_tenant_admin` returns `Ok(true)` unconditionally | `member_is_denied…` fails: the member `GET` returns `200` |
//! | the `UPDATE` drops `AND version = $4` | `stale_expected_version…` fails: both concurrent saves return `200` |
//! | `0032` policies become `USING (true) WITH CHECK (true)` on a fresh database | `member_is_denied…` fails: tenant B reads tenant A's row (`1`, not `0`) |
//! | `is_tenant_published_agent` ignores `principal_kind = 'tenant'` | `invalid_policy…` fails: an owner-only agent is accepted as the default |
use crate::common::*;

use std::error::Error;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_core::ai_policy::AiPolicy;
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

struct Fx {
    pool: DbPool,
    tenant_a: TenantId,
    admin_a: UserId,
    admin_a_token: String,
    member_a_token: String,
    wildcard_a_token: String,
    mcp_writer_a_token: String,
    tenant_b: TenantId,
    admin_b: UserId,
    admin_b_token: String,
    app: Router,
}

#[derive(Debug, Deserialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Debug, Deserialize)]
struct ErrorBody {
    code: String,
    #[serde(default)]
    errors: Vec<FieldErrorBody>,
}

#[derive(Debug, Deserialize)]
struct FieldErrorBody {
    field: String,
    #[serde(rename = "code")]
    code: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PolicyEnvelope {
    policy: Value,
    version: i32,
    updated_at: Option<String>,
    updated_by: Option<Uuid>,
    capabilities: Capabilities,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Capabilities {
    safety_model: bool,
    decision_model: bool,
}

fn request(
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> TestResult<Request<Body>> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    match body {
        Some(value) => Ok(builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(value.to_string()))?),
        None => Ok(builder.body(Body::empty())?),
    }
}

async fn send(f: &Fx, req: Request<Body>) -> TestResult<(StatusCode, String)> {
    let res: Response = f.app.clone().oneshot(req).await?;
    let status = res.status();
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok((status, String::from_utf8(bytes.to_vec())?))
}

async fn get_policy(f: &Fx, token: &str) -> TestResult<(StatusCode, String)> {
    send(
        f,
        request(Method::GET, "/v1/admin/ai-policy", Some(token), None)?,
    )
    .await
}

async fn get_policy_json(f: &Fx, token: &str) -> TestResult<PolicyEnvelope> {
    let (status, body) = get_policy(f, token).await?;
    assert_eq!(status, StatusCode::OK, "GET /v1/admin/ai-policy: {body}");
    Ok(serde_json::from_str(&body)?)
}

async fn patch_policy(
    f: &Fx,
    token: &str,
    policy: &Value,
    expected_version: i32,
) -> TestResult<(StatusCode, String)> {
    let body = json!({ "policy": policy, "expectedVersion": expected_version });
    send(
        f,
        request(
            Method::PATCH,
            "/v1/admin/ai-policy",
            Some(token),
            Some(&body),
        )?,
    )
    .await
}

/// Gives `user` a role whose only permission is `permissions`, the way `/v1/admin/roles` would.
async fn add_role(
    pool: &DbPool,
    tenant: TenantId,
    actor: UserId,
    user: UserId,
    slug: &str,
    permissions: &[&str],
) -> TestResult<()> {
    let mut tx = pool.begin_tenant(tenant, Some(actor)).await?;
    let role_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) VALUES ($1, $2, $3, $3, $4)",
    )
    .bind(role_id)
    .bind(tenant.as_uuid())
    .bind(slug)
    .bind(permissions.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .bind(role_id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Who an agent is shared with. `Owner` is the realistic trap: published, shared, but private.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Grant {
    Owner,
    Tenant,
}

/// Seeds one published agent and the grant its default-agent candidate needs.
async fn seed_agent(
    pool: &DbPool,
    tenant: TenantId,
    owner: UserId,
    grant: Grant,
) -> TestResult<Uuid> {
    let agent_id = Uuid::now_v7();
    let version_id = Uuid::now_v7();
    let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
    sqlx::query(
        "INSERT INTO agents (id, tenant_id, owner_user_id, name, intended_purpose) \
         VALUES ($1, $2, $3, 'Helpdesk', 'helpdesk')",
    )
    .bind(agent_id)
    .bind(tenant.as_uuid())
    .bind(owner.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO agent_versions \
           (id, tenant_id, agent_id, version, published_by, name, intended_purpose) \
         VALUES ($1, $2, $3, 1, $4, 'Helpdesk', 'helpdesk')",
    )
    .bind(version_id)
    .bind(tenant.as_uuid())
    .bind(agent_id)
    .bind(owner.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query("UPDATE agents SET published_version_id = $2 WHERE id = $1")
        .bind(agent_id)
        .bind(version_id)
        .execute(tx.conn())
        .await?;
    let (principal_kind, principal_id) = match grant {
        Grant::Owner => ("user", owner.as_uuid()),
        Grant::Tenant => ("tenant", tenant.as_uuid()),
    };
    sqlx::query(
        "INSERT INTO resource_grants \
           (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, \
            access_level) \
         VALUES ($1, $2, 'agent', $3, $4, $5, 'view')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(agent_id)
    .bind(principal_kind)
    .bind(principal_id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(agent_id)
}

async fn fixture() -> TestResult<Option<Fx>> {
    let migrator_url = std::env::var("MIGRATOR_DATABASE_URL").ok();
    let app_url = std::env::var("DATABASE_URL").ok();
    let (Some(migrator_url), Some(app_url)) = (migrator_url, app_url) else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(None);
    };
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 8).await?;

    let tenant_a = new_tenant(&pool, "ai-policy-a").await?;
    let tenant_b = new_tenant(&pool, "ai-policy-b").await?;
    let admin_a = new_user(&pool, "admin-a").await?;
    let member_a = new_user(&pool, "member-a").await?;
    let wildcard_a = new_user(&pool, "wildcard-a").await?;
    let admin_b = new_user(&pool, "admin-b").await?;
    let mcp_writer_a = new_user(&pool, "mcp-writer-a").await?;
    add_membership(&pool, tenant_a, admin_a, "admin").await?;
    add_membership(&pool, tenant_a, member_a, "member").await?;
    add_membership(&pool, tenant_a, wildcard_a, "member").await?;
    add_membership(&pool, tenant_b, admin_b, "admin").await?;
    add_role(&pool, tenant_a, admin_a, wildcard_a, "everything", &["*"]).await?;
    add_membership(&pool, tenant_a, mcp_writer_a, "member").await?;
    add_role(
        &pool,
        tenant_a,
        admin_a,
        mcp_writer_a,
        "mcp-writer",
        &["mcp.write"],
    )
    .await?;

    let admin_a_token = SessionService::issue_bearer_session(
        &pool,
        tenant_a,
        admin_a,
        ClientKind::Web,
        "ai-policy-admin-a",
    )
    .await?
    .access_token;
    let member_a_token = SessionService::issue_bearer_session(
        &pool,
        tenant_a,
        member_a,
        ClientKind::Web,
        "ai-policy-member-a",
    )
    .await?
    .access_token;
    let wildcard_a_token = SessionService::issue_bearer_session(
        &pool,
        tenant_a,
        wildcard_a,
        ClientKind::Web,
        "ai-policy-wildcard-a",
    )
    .await?
    .access_token;
    let mcp_writer_a_token = SessionService::issue_bearer_session(
        &pool,
        tenant_a,
        mcp_writer_a,
        ClientKind::Web,
        "ai-policy-mcp-writer-a",
    )
    .await?
    .access_token;
    let admin_b_token = SessionService::issue_bearer_session(
        &pool,
        tenant_b,
        admin_b,
        ClientKind::Web,
        "ai-policy-admin-b",
    )
    .await?
    .access_token;
    let (app, _) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        safety_model_configured: true,
        ..AppState::default()
    });
    Ok(Some(Fx {
        pool,
        tenant_a,
        admin_a,
        admin_a_token,
        member_a_token,
        wildcard_a_token,
        mcp_writer_a_token,
        tenant_b,
        admin_b,
        admin_b_token,
        app,
    }))
}

async fn history_versions(f: &Fx, tenant: TenantId) -> TestResult<Vec<i32>> {
    let mut tx = f.pool.begin_tenant(tenant, Some(f.admin_a)).await?;
    let versions: Vec<i32> = sqlx::query_scalar(
        "SELECT version FROM ai_policy_versions WHERE tenant_id = $1 ORDER BY version",
    )
    .bind(tenant.as_uuid())
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(versions)
}

// ---------------------------------------------------------------------------
// 1. Defaults, round trip, history and audit
// ---------------------------------------------------------------------------

#[tokio::test]
async fn missing_row_serves_defaults_and_patch_round_trips() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let defaults = serde_json::to_value(AiPolicy::default())?;

    let before = get_policy_json(&f, &f.admin_a_token).await?;
    assert_eq!(before.version, 0);
    assert_eq!(before.policy, defaults);
    assert_eq!(before.updated_at, None, "never configured must stay null");
    assert_eq!(before.updated_by, None);
    assert!(
        before.capabilities.safety_model,
        "capability comes from AppState"
    );
    assert!(
        !before.capabilities.decision_model,
        "no decision-model key is configured in this fixture"
    );

    // A capability-less deployment reports false, and only the boolean exists in the body.
    let (plain, _) = build_router_and_openapi(AppState {
        db: Some(f.pool.clone()),
        ..AppState::default()
    });
    let res = plain
        .oneshot(request(
            Method::GET,
            "/v1/admin/ai-policy",
            Some(&f.admin_a_token),
            None,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&res.into_body().collect().await?.to_bytes())?;
    assert_eq!(
        body.pointer("/capabilities/safetyModel"),
        Some(&json!(false))
    );
    assert_eq!(
        body.pointer("/capabilities/decisionModel"),
        Some(&json!(false))
    );
    assert_eq!(
        body.get("capabilities")
            .and_then(|caps| caps.as_object())
            .map(|o| o.len()),
        Some(2),
        "capabilities must not leak a URL, a key or anything else"
    );
    // `engine` is null by default (automatic), so the deployment decides: no key here, so the
    // language model is the effective backend and Admin can say "Automatic (Language model)".
    assert_eq!(body.pointer("/policy/routing/engine"), Some(&Value::Null));
    assert_eq!(
        body.pointer("/effectiveEngine").and_then(Value::as_str),
        Some("llm")
    );

    let mut edited = defaults.clone();
    if let Some(value) = edited.pointer_mut("/routing/switchThreshold") {
        *value = json!(0.5);
    }
    let (status, body) = patch_policy(&f, &f.admin_a_token, &edited, 0).await?;
    assert_eq!(status, StatusCode::OK, "PATCH: {body}");
    let saved: PolicyEnvelope = serde_json::from_str(&body)?;
    assert_eq!(saved.version, 1);
    assert_eq!(saved.updated_at.as_deref().map(str::len), Some(24));
    assert_eq!(saved.updated_by, Some(f.admin_a.as_uuid()));
    assert_eq!(
        saved.policy.pointer("/routing/switchThreshold"),
        Some(&json!(0.5))
    );

    let after = get_policy_json(&f, &f.admin_a_token).await?;
    assert_eq!(after.version, 1);
    assert_eq!(after.policy, saved.policy);
    assert!(after.updated_at.is_some());

    assert_eq!(history_versions(&f, f.tenant_a).await?, vec![1]);
    let mut tx = f.pool.begin_tenant(f.tenant_a, Some(f.admin_a)).await?;
    let metadata: Value = sqlx::query_scalar(
        "SELECT metadata FROM audit_events \
         WHERE tenant_id = $1 AND action = 'ai_policy.updated'",
    )
    .bind(f.tenant_a.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(metadata.get("fromVersion"), Some(&json!(0)));
    assert_eq!(metadata.get("toVersion"), Some(&json!(1)));
    assert_eq!(
        metadata.get("retractedRetention"),
        None,
        "the audit row names versions, never the document"
    );

    // A second save writes version 2 and a second history row.
    let (status, _) = patch_policy(&f, &f.admin_a_token, &defaults, 1).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(history_versions(&f, f.tenant_a).await?, vec![1, 2]);
    Ok(())
}

// ---------------------------------------------------------------------------
// 2. Optimistic concurrency
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stale_expected_version_conflicts_and_concurrent_saves_are_serialised() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let defaults = serde_json::to_value(AiPolicy::default())?;
    let (status, body) = patch_policy(&f, &f.admin_a_token, &defaults, 0).await?;
    assert_eq!(status, StatusCode::OK, "PATCH: {body}");

    let (status, body) = patch_policy(&f, &f.admin_a_token, &defaults, 0).await?;
    assert_eq!(status, StatusCode::CONFLICT, "stale version: {body}");
    let error: ErrorEnvelope = serde_json::from_str(&body)?;
    assert_eq!(error.error.code, "conflict");
    assert_eq!(get_policy_json(&f, &f.admin_a_token).await?.version, 1);

    // Two admins who both loaded version 1 save at once: exactly one wins.
    let one = patch_policy(&f, &f.admin_a_token, &defaults, 1);
    let two = patch_policy(&f, &f.admin_a_token, &defaults, 1);
    let (first, second) = tokio::join!(one, two);
    let (first, second) = (first?, second?);
    let statuses = [first.0, second.0];
    assert_eq!(
        statuses
            .iter()
            .filter(|status| **status == StatusCode::OK)
            .count(),
        1,
        "exactly one concurrent save may win: {statuses:?}"
    );
    assert_eq!(
        statuses
            .iter()
            .filter(|status| **status == StatusCode::CONFLICT)
            .count(),
        1,
        "the loser must be a 409: {statuses:?}"
    );
    assert_eq!(get_policy_json(&f, &f.admin_a_token).await?.version, 2);
    assert_eq!(history_versions(&f, f.tenant_a).await?, vec![1, 2]);
    Ok(())
}

// ---------------------------------------------------------------------------
// 3. Validation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn invalid_documents_and_unusable_default_agents_are_field_errors() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let defaults = serde_json::to_value(AiPolicy::default())?;

    let mut invalid = defaults.clone();
    if let Some(value) = invalid.pointer_mut("/routing/switchThreshold") {
        *value = json!(1.5);
    }
    let (status, body) = patch_policy(&f, &f.admin_a_token, &invalid, 0).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "out of range: {body}");
    let error: ErrorEnvelope = serde_json::from_str(&body)?;
    assert_eq!(error.error.code, "invalid_request");
    assert!(
        error
            .error
            .errors
            .iter()
            .any(|field| field.field == "/policy/routing/switchThreshold"),
        "pointers address the body under /policy: {:?}",
        error.error.errors
    );
    assert_eq!(
        get_policy_json(&f, &f.admin_a_token).await?.version,
        0,
        "a rejected document writes nothing"
    );

    // A look-ahead is valid JavaScript but not valid for the linear-time engine chat uses: it is
    // a field error on save, never a policy that later fails every chat turn.
    let mut lookahead = defaults.clone();
    if let Some(custom) = lookahead.pointer_mut("/pii/custom") {
        *custom = json!([{
            "name": "Employee number",
            "entity": "EMPLOYEE_NUMBER",
            "enabled": true,
            "patterns": [{ "regex": "EMP-(?=\\d{6})", "score": 0.6 }],
            "context": [],
            "validator": "none",
            "denyList": [],
            "input": "mask",
            "output": "mask",
            "minScore": 0.5
        }]);
    }
    let (status, body) = patch_policy(&f, &f.admin_a_token, &lookahead, 0).await?;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "look-ahead pattern: {body}"
    );
    let error: ErrorEnvelope = serde_json::from_str(&body)?;
    assert!(
        error
            .error
            .errors
            .iter()
            .any(|field| field.field == "/policy/pii/custom/0/patterns/0/regex"),
        "the pattern is pointed at: {:?}",
        error.error.errors
    );

    // A well-formed policy is rejected when the default agent is unknown …
    let mut unknown_agent = defaults.clone();
    if let Some(value) = unknown_agent.pointer_mut("/routing") {
        value["defaultAgentId"] = json!(Uuid::now_v7());
    }
    let (status, body) = patch_policy(&f, &f.admin_a_token, &unknown_agent, 0).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unknown agent: {body}");
    let error: ErrorEnvelope = serde_json::from_str(&body)?;
    assert!(
        error
            .error
            .errors
            .iter()
            .any(|field| field.field == "/policy/routing/defaultAgentId"),
        "{:?}",
        error.error.errors
    );

    // … and when it exists, is published, but is only shared with one person.
    let private_agent = seed_agent(&f.pool, f.tenant_a, f.admin_a, Grant::Owner).await?;
    let mut private = defaults.clone();
    if let Some(value) = private.pointer_mut("/routing") {
        value["defaultAgentId"] = json!(private_agent);
    }
    let (status, body) = patch_policy(&f, &f.admin_a_token, &private, 0).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "ungranted agent: {body}");
    let error: ErrorEnvelope = serde_json::from_str(&body)?;
    assert!(
        error
            .error
            .errors
            .iter()
            .any(|field| field.code == "invalid_value"
                && field.field == "/policy/routing/defaultAgentId")
    );

    // A published, tenant-wide agent is accepted.
    let shared = seed_agent(&f.pool, f.tenant_a, f.admin_a, Grant::Tenant).await?;
    let mut valid = defaults.clone();
    if let Some(value) = valid.pointer_mut("/routing") {
        value["defaultAgentId"] = json!(shared);
    }
    let (status, body) = patch_policy(&f, &f.admin_a_token, &valid, 0).await?;
    assert_eq!(status, StatusCode::OK, "shared agent: {body}");
    let saved: PolicyEnvelope = serde_json::from_str(&body)?;
    assert_eq!(
        saved.policy.pointer("/routing/defaultAgentId"),
        Some(&json!(shared))
    );
    Ok(())
}

/// Saving an agent as the default while someone deletes it: whichever wins, the policy never ends
/// up pointing at a deleted agent.
#[tokio::test]
async fn saving_and_deleting_the_default_agent_at_once_never_leaves_it_dangling() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    // The admin membership alone carries no `agent.delete`.
    add_role(&f.pool, f.tenant_a, f.admin_a, f.admin_a, "all", &["*"]).await?;
    for round in 0..24 {
        let agent = seed_agent(&f.pool, f.tenant_a, f.admin_a, Grant::Tenant).await?;
        let mut tx = f.pool.begin_tenant(f.tenant_a, Some(f.admin_a)).await?;
        sqlx::query(
            "INSERT INTO resource_grants \
               (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, \
                access_level) \
             VALUES ($1, $2, 'agent', $3, 'user', $4, 'admin')",
        )
        .bind(Uuid::now_v7())
        .bind(f.tenant_a.as_uuid())
        .bind(agent)
        .bind(f.admin_a.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;

        let current = get_policy_json(&f, &f.admin_a_token).await?;
        let mut policy = current.policy.clone();
        if let Some(routing) = policy.pointer_mut("/routing") {
            routing["defaultAgentId"] = json!(agent);
        }
        // Either side may lead, so both orders are exercised.
        let (save_after, delete_after) = if round % 2 == 0 {
            (0, round)
        } else {
            (round, 0)
        };
        let (saved, deleted) = tokio::join!(
            async {
                tokio::time::sleep(std::time::Duration::from_micros(save_after * 150)).await;
                patch_policy(&f, &f.admin_a_token, &policy, current.version).await
            },
            async {
                tokio::time::sleep(std::time::Duration::from_micros(delete_after * 150)).await;
                let uri = format!("/v1/agents/{agent}");
                send(
                    &f,
                    request(Method::DELETE, &uri, Some(&f.admin_a_token), None)?,
                )
                .await
            }
        );
        let (saved, deleted) = (saved?, deleted?);
        match (saved.0, deleted.0) {
            (StatusCode::OK, StatusCode::CONFLICT)
            | (StatusCode::BAD_REQUEST, StatusCode::NO_CONTENT) => {}
            _ => return Err(format!("round {round}: save {saved:?}, delete {deleted:?}").into()),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 4. Authorization and tenant isolation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn member_is_denied_and_another_tenant_admin_cannot_reach_the_policy() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let defaults = serde_json::to_value(AiPolicy::default())?;
    let mut edited = defaults.clone();
    if let Some(value) = edited.pointer_mut("/routing/switchThreshold") {
        *value = json!(0.4);
    }
    let (status, body) = patch_policy(&f, &f.admin_a_token, &edited, 0).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "owner admin positive control: {body}"
    );

    // A plain member is refused on both verbs.
    let (status, body) = get_policy(&f, &f.member_a_token).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "member GET: {body}");
    let error: ErrorEnvelope = serde_json::from_str(&body)?;
    assert_eq!(error.error.code, "permission_denied");
    let (status, _) = patch_policy(&f, &f.member_a_token, &defaults, 1).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A role holding only the `*` wildcard is an administrator, as it is for every
    // `RbacStore::authorize` resource check.
    let (status, body) = get_policy(&f, &f.wildcard_a_token).await?;
    assert_eq!(status, StatusCode::OK, "wildcard admin: {body}");

    // A narrower admin permission may read the policy but not change it: switching guardrails off
    // needs full tenant administration.
    let (status, body) = get_policy(&f, &f.mcp_writer_a_token).await?;
    assert_eq!(status, StatusCode::OK, "mcp.write may read: {body}");
    let (status, body) = patch_policy(&f, &f.mcp_writer_a_token, &defaults, 1).await?;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "mcp.write must not change it: {body}"
    );

    // Tenant B's admin gets its own defaults (positive control for the route on tenant B) and its
    // write cannot touch tenant A's row.
    let before_b = get_policy_json(&f, &f.admin_b_token).await?;
    assert_eq!(before_b.version, 0);
    assert_eq!(before_b.policy, defaults);
    let (status, _) = patch_policy(&f, &f.admin_b_token, &defaults, 1).await?;
    assert_eq!(status, StatusCode::CONFLICT, "B has no version 1 to update");

    let after_a = get_policy_json(&f, &f.admin_a_token).await?;
    assert_eq!(after_a.version, 1);
    assert_eq!(after_a.policy, edited);

    // `USING`: even naming tenant A's id, tenant B's transaction sees nothing.
    let mut tx_b = f.pool.begin_tenant(f.tenant_b, Some(f.admin_b)).await?;
    let visible: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM tenant_ai_policies WHERE tenant_id = $1")
            .bind(f.tenant_a.as_uuid())
            .fetch_one(tx_b.conn())
            .await?;
    let visible_history: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM ai_policy_versions WHERE tenant_id = $1")
            .bind(f.tenant_a.as_uuid())
            .fetch_one(tx_b.conn())
            .await?;
    tx_b.commit().await?;
    assert_eq!(visible, 0, "tenant B must not read tenant A's policy row");
    assert_eq!(
        visible_history, 0,
        "tenant B must not read tenant A's policy history"
    );

    // `WITH CHECK`: tenant B cannot write a row for tenant A.
    let mut tx_b = f.pool.begin_tenant(f.tenant_b, Some(f.admin_b)).await?;
    let forged = sqlx::query(
        "INSERT INTO tenant_ai_policies (tenant_id, policy, version) \
         VALUES ($1, '{}'::jsonb, 9)",
    )
    .bind(f.tenant_a.as_uuid())
    .execute(tx_b.conn())
    .await;
    assert!(
        forged.is_err(),
        "the WITH CHECK policy must refuse a cross-tenant insert"
    );
    tx_b.rollback().await?;
    Ok(())
}
