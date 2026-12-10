//! Retracted-answer retention end to end (`docs/design/decision-engine.md` §4.3 step 4, §10
//! decision 3).
//!
//! The tenant setting `retracted_retention` promised the admin that a withdrawn answer is kept as a
//! keyed digest, or as the sealed text an audit reader can open, for 30 days. These tests prove the
//! promise on the wire and in the rows: what the write keeps for each mode, who may read it, what an
//! expired row does, and that the text never comes back through the chat surface.
//!
//! The retraction itself is real: no model is configured, so the deterministic echo answers, and the
//! tenant policy makes an e-mail address in the answer an L0 `block`, which is the `pii_output`
//! retraction path. The answer text is therefore exactly `Echo: <prompt>` and easy to assert on.
//!
//! Proof-of-failure (each mutation observed RED, then restored):
//!
//! | mutation | observed result |
//! |---|---|
//! | drop `authorize_audit_read` from the route | `reading_requires_the_audit_log_permission` fails (403 becomes 200) |
//! | `USING (true)` on `retracted_answers_isolation` | `another_tenant_cannot_read_a_withdrawn_answer` fails (404 becomes 200) |
//! | remove `AND expires_at > now()` from the read | `an_expired_row_is_not_found_before_any_purge_runs` fails (404 becomes 200) |
//! | write the row for incognito chats | `incognito_never_writes_a_row` fails |

use std::error::Error;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_core::ai_policy::{AiPolicy, BuiltinEntity, GuardMode, PiiAction, RetractedRetention};
use agents_db::DbPool;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// The prompt whose answer is retracted: the echo carries the address, and the policy blocks it on
/// output.
const RETRACTABLE: &str = "please mail bob@example.test about the invoice";
/// The answer the user received before it was withdrawn: the echo, with L0 already having masked the
/// address. The retained copy must be this text and not the raw upstream one.
const WITHHELD_ANSWER: &str = "Echo: please mail [EMAIL] about the invoice";
const DEV_SECRET: &[u8] = b"retention-test-server-secret-0123456789";

/// The server secret is part of the fixture: without it a keyed digest would fall back to the
/// development constant, and the digest tests would compare two different fallbacks.
fn app(pool: &DbPool) -> Router {
    build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        preview_signing_secret: Some(std::sync::Arc::from(DEV_SECRET)),
        ..AppState::default()
    })
    .0
}

struct Fx {
    pool: DbPool,
}

fn require_urls() -> Option<(String, String)> {
    Some((
        std::env::var("MIGRATOR_DATABASE_URL").ok()?,
        std::env::var("DATABASE_URL").ok()?,
    ))
}

/// One tenant with an audit-reading admin and a plain member.
struct Tenant {
    id: TenantId,
    admin: UserId,
    admin_token: String,
    member_token: String,
}

impl Fx {
    async fn new() -> TestResult<Option<Self>> {
        let Some((migrator_url, app_url)) = require_urls() else {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
            );
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        Ok(Some(Self {
            pool: DbPool::connect(&app_url, 6).await?,
        }))
    }

    /// Seeds one tenant whose policy keeps retracted answers the given way.
    async fn tenant(&self, retention: RetractedRetention) -> TestResult<Tenant> {
        let id = TenantId::new();
        let admin = UserId::new();
        let member = UserId::new();
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Retention')")
            .bind(id.as_uuid())
            .bind(format!("retention-{id}"))
            .execute(self.pool.raw_pool())
            .await?;
        sqlx::query(
            "INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Admin'), ($3, $4, 'Member')",
        )
        .bind(admin.as_uuid())
        .bind(format!("retention-admin-{admin}@example.test"))
        .bind(member.as_uuid())
        .bind(format!("retention-member-{member}@example.test"))
        .execute(self.pool.raw_pool())
        .await?;
        {
            let mut tx = self.pool.begin_tenant(id, Some(admin)).await?;
            for (user, slug) in [(admin, "admin"), (member, "member")] {
                sqlx::query(
                    "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
                     VALUES ($1, $2, $3, $4)",
                )
                .bind(Uuid::now_v7())
                .bind(id.as_uuid())
                .bind(user.as_uuid())
                .bind(slug)
                .execute(tx.conn())
                .await?;
            }
            let audit_role = RbacStore::create_role(
                &mut tx,
                "tenant_admin",
                "Tenant Admin",
                &["tenant.view".to_owned(), "audit.read".to_owned()],
            )
            .await?;
            RbacStore::assign_role(&mut tx, admin, audit_role, None).await?;
            let member_role =
                RbacStore::create_role(&mut tx, "member", "Member", &["tenant.view".to_owned()])
                    .await?;
            RbacStore::assign_role(&mut tx, member, member_role, None).await?;
            RbacStore::upsert_resource_grant(
                &mut tx,
                "tenant",
                id.as_uuid(),
                PrincipalKind::User,
                admin.as_uuid(),
                AccessLevel::Admin,
            )
            .await?;
            let document = serde_json::to_value(retention_policy(retention))?;
            sqlx::query(
                "INSERT INTO tenant_ai_policies (tenant_id, policy, version) VALUES ($1, $2, 1)",
            )
            .bind(id.as_uuid())
            .bind(document)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let admin_token =
            SessionService::issue_bearer_session(&self.pool, id, admin, ClientKind::Web, "test")
                .await?
                .access_token;
        let member_token =
            SessionService::issue_bearer_session(&self.pool, id, member, ClientKind::Web, "test")
                .await?
                .access_token;
        Ok(Tenant {
            id,
            admin,
            admin_token,
            member_token,
        })
    }

    /// The retained row for one message, read through the tenant's own RLS context.
    async fn stored(
        &self,
        tenant: TenantId,
        message_id: Uuid,
    ) -> TestResult<Option<(String, Vec<u8>, Option<Value>, i64)>> {
        let mut tx = self.pool.begin_tenant(tenant, None).await?;
        let row = sqlx::query_as(
            "SELECT retention, content_hmac, sealed_content, \
                    (EXTRACT(EPOCH FROM (expires_at - created_at)) / 86400)::bigint AS window_days \
             FROM retracted_answers WHERE message_id = $1",
        )
        .bind(message_id)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Every successful read of a retained answer: who read it and what the audit row says.
    async fn audit_reads(&self, tenant: TenantId) -> TestResult<Vec<(Option<Uuid>, Value)>> {
        let mut tx = self.pool.begin_tenant(tenant, None).await?;
        let rows: Vec<(Option<Uuid>, Value)> = sqlx::query_as(
            "SELECT actor_user_id, metadata FROM audit_events \
             WHERE action = 'audit.retracted_answer.read' ORDER BY occurred_at",
        )
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

/// The default policy with the topic layer off (no decision call) and an e-mail in the answer
/// blocked, which is the retraction under test.
fn retention_policy(retention: RetractedRetention) -> AiPolicy {
    let mut policy = AiPolicy::default();
    policy.topics.mode = GuardMode::Off;
    for rule in &mut policy.pii.builtins {
        if rule.entity == BuiltinEntity::Email {
            rule.input = PiiAction::Mask;
            rule.output = PiiAction::Block;
        }
    }
    policy.retracted_retention = retention;
    policy
}

fn request(
    method: Method,
    uri: &str,
    token: &str,
    body: Option<&Value>,
) -> TestResult<Request<Body>> {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    match body {
        Some(value) => Ok(builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(value.to_string()))?),
        None => Ok(builder.body(Body::empty())?),
    }
}

async fn send(app: &Router, req: Request<Body>) -> TestResult<(StatusCode, String)> {
    let res: Response = app.clone().oneshot(req).await?;
    let status = res.status();
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok((status, String::from_utf8(bytes.to_vec())?))
}

async fn create_chat(app: &Router, token: &str, incognito: bool) -> TestResult<Uuid> {
    let (status, body) = send(
        app,
        request(
            Method::POST,
            "/v1/chats",
            token,
            Some(&json!({"title": "Retention", "isIncognito": incognito})),
        )?,
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "create chat: {body}");
    let created: Value = serde_json::from_str(&body)?;
    Ok(created
        .get("id")
        .and_then(Value::as_str)
        .ok_or("chat id missing")?
        .parse()?)
}

/// Posts the retractable turn and returns the id of its withdrawn assistant message.
async fn post_retracted(app: &Router, token: &str, session: Uuid) -> TestResult<Uuid> {
    let (status, sse) = send(
        app,
        request(
            Method::POST,
            &format!("/v1/chats/{session}/messages"),
            token,
            Some(&json!({"content": RETRACTABLE})),
        )?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "post message: {sse}");
    assert!(
        sse.contains(r#""reason_code":"pii_output""#),
        "the answer must be withdrawn by the output rule: {sse}"
    );
    let (status, body) = send(
        app,
        request(Method::GET, &format!("/v1/chats/{session}"), token, None)?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "chat detail: {body}");
    let detail: Value = serde_json::from_str(&body)?;
    let messages = detail
        .get("messages")
        .and_then(Value::as_array)
        .ok_or("messages missing")?;
    let retracted = messages
        .iter()
        .find(|message| message.get("status").and_then(Value::as_str) == Some("retracted"))
        .ok_or("no retracted message in the chat")?;
    Ok(retracted
        .get("id")
        .and_then(Value::as_str)
        .ok_or("message id missing")?
        .parse()?)
}

async fn read_retracted(
    app: &Router,
    token: &str,
    message_id: Uuid,
) -> TestResult<(StatusCode, String)> {
    send(
        app,
        request(
            Method::GET,
            &format!("/v1/admin/audit/retracted/{message_id}"),
            token,
            None,
        )?,
    )
    .await
}

// ---------------------------------------------------------------------------
// The modes
// ---------------------------------------------------------------------------

#[tokio::test]
async fn each_retention_mode_stores_what_it_promises() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let app = app(&f.pool);

    // none: the retraction leaves no copy at all.
    let none = f.tenant(RetractedRetention::None).await?;
    let chat = create_chat(&app, &none.admin_token, false).await?;
    let message_id = post_retracted(&app, &none.admin_token, chat).await?;
    assert_eq!(
        f.stored(none.id, message_id).await?,
        None,
        "retention=none must not write a row"
    );
    let (status, _) = read_retracted(&app, &none.admin_token, message_id).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // hash: a keyed digest and no text.
    let hashed = f.tenant(RetractedRetention::Hash).await?;
    let chat = create_chat(&app, &hashed.admin_token, false).await?;
    let message_id = post_retracted(&app, &hashed.admin_token, chat).await?;
    let (retention, hmac, sealed, window_days) = f
        .stored(hashed.id, message_id)
        .await?
        .ok_or("hash mode must write a row")?;
    assert_eq!(retention, "hash");
    assert_eq!(hmac.len(), 32, "the digest is the full HMAC-SHA256 output");
    assert_eq!(sealed, None, "hash mode must not store the text");
    assert_eq!(window_days, 30, "the retention window is 30 days");
    // A bare SHA-256 of the answer is a lookup table away from the text; the stored digest is not it.
    let bare = hex(&sha2_digest(WITHHELD_ANSWER));
    assert_ne!(
        hex(&hmac),
        bare,
        "the digest must be keyed, never a plain SHA-256"
    );
    let (status, body) = read_retracted(&app, &hashed.admin_token, message_id).await?;
    assert_eq!(status, StatusCode::OK, "hash read: {body}");
    let dto: Value = serde_json::from_str(&body)?;
    assert_eq!(dto.get("retention").and_then(Value::as_str), Some("hash"));
    assert_eq!(
        dto.get("reasonCode").and_then(Value::as_str),
        Some("pii_output")
    );
    assert!(
        dto.get("content").is_none(),
        "the hash mode kept no text to return: {body}"
    );

    // encrypted: the same digest plus the sealed text, which an audit reader gets back unchanged.
    let sealed_tenant = f.tenant(RetractedRetention::Encrypted).await?;
    let chat = create_chat(&app, &sealed_tenant.admin_token, false).await?;
    let message_id = post_retracted(&app, &sealed_tenant.admin_token, chat).await?;
    let (retention, hmac, sealed, _) = f
        .stored(sealed_tenant.id, message_id)
        .await?
        .ok_or("encrypted mode must write a row")?;
    assert_eq!(retention, "encrypted");
    assert_eq!(hmac.len(), 32);
    assert!(
        sealed.is_some(),
        "encrypted mode must store the sealed content"
    );
    let (status, body) = read_retracted(&app, &sealed_tenant.admin_token, message_id).await?;
    assert_eq!(status, StatusCode::OK, "encrypted read: {body}");
    let dto: Value = serde_json::from_str(&body)?;
    assert_eq!(
        dto.get("content").and_then(Value::as_str),
        Some(WITHHELD_ANSWER),
        "an audit reader must get the withdrawn text back: {body}"
    );
    assert!(
        body.contains("pii_output"),
        "the reason travels with the copy: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn incognito_never_writes_a_row() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let app = app(&f.pool);
    // The policy asks for the strongest retention; incognito still wins.
    let tenant = f.tenant(RetractedRetention::Encrypted).await?;
    let chat = create_chat(&app, &tenant.admin_token, true).await?;
    let message_id = post_retracted(&app, &tenant.admin_token, chat).await?;
    assert_eq!(
        f.stored(tenant.id, message_id).await?,
        None,
        "an incognito chat must never keep a retracted answer"
    );
    Ok(())
}

#[tokio::test]
async fn reading_requires_the_audit_log_permission() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let app = app(&f.pool);
    let tenant = f.tenant(RetractedRetention::Encrypted).await?;
    let chat = create_chat(&app, &tenant.admin_token, false).await?;
    let message_id = post_retracted(&app, &tenant.admin_token, chat).await?;

    // Negative: the plain member cannot read the audit log.
    let (status, body) = read_retracted(&app, &tenant.member_token, message_id).await?;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a member without audit.read must be refused: {body}"
    );
    // Positive control: the same row is readable by the audit reader, so the 403 is about the
    // permission and not about a route that never reaches the row.
    let (status, body) = read_retracted(&app, &tenant.admin_token, message_id).await?;
    assert_eq!(status, StatusCode::OK, "audit reader: {body}");
    Ok(())
}

#[tokio::test]
async fn another_tenant_cannot_read_a_withdrawn_answer() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let app = app(&f.pool);
    let owner = f.tenant(RetractedRetention::Encrypted).await?;
    let other = f.tenant(RetractedRetention::Encrypted).await?;
    let chat = create_chat(&app, &owner.admin_token, false).await?;
    let message_id = post_retracted(&app, &owner.admin_token, chat).await?;

    let (status, body) = read_retracted(&app, &other.admin_token, message_id).await?;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "another tenant's message must look missing, not forbidden: {body}"
    );
    // Positive control: the owner reads the very same id.
    let (status, _) = read_retracted(&app, &owner.admin_token, message_id).await?;
    assert_eq!(status, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn an_expired_row_is_not_found_before_any_purge_runs() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let app = app(&f.pool);
    let tenant = f.tenant(RetractedRetention::Encrypted).await?;
    let chat = create_chat(&app, &tenant.admin_token, false).await?;
    let message_id = post_retracted(&app, &tenant.admin_token, chat).await?;
    {
        // Age the row without an UPDATE grant: it is rewritten with an already-expired window,
        // exactly as a row that aged out looks. The sweeper is not involved, so the next assertion
        // is about the read path alone.
        let mut tx = f.pool.begin_tenant(tenant.id, Some(tenant.admin)).await?;
        let row = sqlx::query_as::<_, (String, Vec<u8>, Option<Value>)>(
            "SELECT retention, content_hmac, sealed_content FROM retracted_answers \
             WHERE message_id = $1",
        )
        .bind(message_id)
        .fetch_one(tx.conn())
        .await?;
        sqlx::query("DELETE FROM retracted_answers WHERE message_id = $1")
            .bind(message_id)
            .execute(tx.conn())
            .await?;
        sqlx::query(
            "INSERT INTO retracted_answers \
               (message_id, tenant_id, reason_code, retention, content_hmac, sealed_content, \
                created_at, expires_at) \
             VALUES ($1, $2, 'pii_output', $3, $4, $5, \
                     now() - INTERVAL '31 days', now() - INTERVAL '1 day')",
        )
        .bind(message_id)
        .bind(tenant.id.as_uuid())
        .bind(&row.0)
        .bind(&row.1)
        .bind(&row.2)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, body) = read_retracted(&app, &tenant.admin_token, message_id).await?;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "an expired row must not be readable even before the purge runs: {body}"
    );
    // The row is still there: the 404 came from the read window, not from a deletion.
    assert!(
        f.stored(tenant.id, message_id).await?.is_some(),
        "the read path must not delete the expired row"
    );
    Ok(())
}

#[tokio::test]
async fn the_digest_differs_across_tenants_for_the_same_text() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let app = app(&f.pool);
    let first = f.tenant(RetractedRetention::Hash).await?;
    let second = f.tenant(RetractedRetention::Hash).await?;
    let mut digests = Vec::new();
    for tenant in [&first, &second] {
        let chat = create_chat(&app, &tenant.admin_token, false).await?;
        let message_id = post_retracted(&app, &tenant.admin_token, chat).await?;
        let (_, hmac, _, _) = f
            .stored(tenant.id, message_id)
            .await?
            .ok_or("hash mode must write a row")?;
        digests.push(hex(&hmac));
    }
    // Both tenants produced the identical answer text; only the tenant binding separates the keys.
    assert_ne!(
        digests.first(),
        digests.get(1),
        "the same text must not produce the same digest in two tenants"
    );
    Ok(())
}

#[tokio::test]
async fn the_withdrawn_text_never_appears_in_the_chat() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let app = app(&f.pool);
    let tenant = f.tenant(RetractedRetention::Encrypted).await?;
    let chat = create_chat(&app, &tenant.admin_token, false).await?;
    post_retracted(&app, &tenant.admin_token, chat).await?;

    let (status, body) = send(
        &app,
        request(
            Method::GET,
            &format!("/v1/chats/{chat}"),
            &tenant.admin_token,
            None,
        )?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "chat detail: {body}");
    assert!(
        !body.contains("Echo:"),
        "a withdrawn answer must stay a tombstone in the chat: {body}"
    );
    let detail: Value = serde_json::from_str(&body)?;
    let retracted = detail
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| {
            messages
                .iter()
                .find(|message| message.get("status").and_then(Value::as_str) == Some("retracted"))
        })
        .ok_or("no retracted message in the chat")?;
    assert_eq!(retracted.get("content").and_then(Value::as_str), Some(""));
    Ok(())
}

#[tokio::test]
async fn each_read_writes_one_audit_row_without_the_text() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let app = app(&f.pool);
    let tenant = f.tenant(RetractedRetention::Encrypted).await?;
    let chat = create_chat(&app, &tenant.admin_token, false).await?;
    let message_id = post_retracted(&app, &tenant.admin_token, chat).await?;

    assert!(
        f.audit_reads(tenant.id).await?.is_empty(),
        "a retraction is not a read"
    );
    let (status, _) = read_retracted(&app, &tenant.admin_token, message_id).await?;
    assert_eq!(status, StatusCode::OK);
    let rows = f.audit_reads(tenant.id).await?;
    assert_eq!(rows.len(), 1, "one read is one audit row");
    let (actor, metadata) = rows.first().ok_or("no audit row")?;
    assert_eq!(
        *actor,
        Some(tenant.admin.as_uuid()),
        "the audit row names who read the copy"
    );
    assert_eq!(
        metadata.get("retention").and_then(Value::as_str),
        Some("encrypted")
    );
    assert!(
        !metadata.to_string().contains(WITHHELD_ANSWER),
        "the audit row must never carry the text: {metadata}"
    );

    // A failed read (the member's 403) is not a successful read and writes nothing.
    let (status, _) = read_retracted(&app, &tenant.member_token, message_id).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        f.audit_reads(tenant.id).await?.len(),
        1,
        "a refused read must not write an audit row"
    );
    Ok(())
}

#[tokio::test]
async fn the_stored_table_is_forced_tenant_isolated() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let (enabled, forced): (bool, bool) = sqlx::query_as(
        "SELECT relrowsecurity, relforcerowsecurity FROM pg_class \
         WHERE relname = 'retracted_answers'",
    )
    .fetch_one(f.pool.raw_pool())
    .await?;
    assert!(enabled, "retracted_answers must ENABLE ROW LEVEL SECURITY");
    assert!(
        forced,
        "retracted_answers must FORCE ROW LEVEL SECURITY so the owner is not exempt"
    );
    let policies: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_policies WHERE tablename = 'retracted_answers'",
    )
    .fetch_one(f.pool.raw_pool())
    .await?;
    assert_eq!(policies, 1, "one tenant policy, no bypass policy");
    for privilege in ["SELECT", "INSERT", "DELETE"] {
        let granted: bool = sqlx::query_scalar("SELECT has_table_privilege('rantai_app', $1, $2)")
            .bind("retracted_answers")
            .bind(privilege)
            .fetch_one(f.pool.raw_pool())
            .await?;
        assert!(granted, "rantai_app must be able to {privilege}");
    }
    let updatable: bool = sqlx::query_scalar("SELECT has_table_privilege('rantai_app', $1, $2)")
        .bind("retracted_answers")
        .bind("UPDATE")
        .fetch_one(f.pool.raw_pool())
        .await?;
    assert!(
        !updatable,
        "a retained answer is write-once, so rantai_app gets no UPDATE"
    );
    Ok(())
}

fn sha2_digest(text: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hasher.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
