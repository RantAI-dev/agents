//! Live PostgreSQL 18 tests for Knowledge Wave 2 & 3: verifiable evidence with grant/ACL
//! revocation, the document version timeline, SHA-256 duplicate detection, the deletion outbox,
//! diagnostics, reindex, and enterprise connectors with idempotent sync.
//!
//! Every denial is paired with the positive control it hides behind. A route that is simply broken
//! (or a suite that never ran) must fail here instead of passing all of its own denials.

use std::error::Error;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

struct Fx {
    app: Router,
    pool: DbPool,
    tenant: TenantId,
    owner: String,
    owner_id: Uuid,
    peer: String,
    peer_id: Uuid,
    peer_email: String,
}

impl Fx {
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
        let pool = DbPool::connect(&app_url, 6).await?;
        let tenant = TenantId::new();
        let owner_id = UserId::new();
        let peer_id = UserId::new();
        let peer_email = format!("kb-wave2-{peer_id}@example.test");

        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'KB Wave 2')")
            .bind(tenant.as_uuid())
            .bind(format!("kb-wave2-{tenant}"))
            .execute(migrator.raw_pool())
            .await?;
        for (user, email) in [
            (owner_id, format!("kb-wave2-{owner_id}@example.test")),
            (peer_id, peer_email.clone()),
        ] {
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'KB Wave 2')")
                .bind(user.as_uuid())
                .bind(email)
                .execute(migrator.raw_pool())
                .await?;
        }
        // The owner gets a real admin role so KB creation is authorised end to end. The peer gets a
        // plain membership with NO role assignments and NO KB grant: that is the "teammate who
        // cannot see this KB" the evidence endpoint must refuse.
        {
            let mut tx = pool.begin_tenant(tenant, None).await?;
            let role =
                RbacStore::create_role(&mut tx, "admin", "KB Wave 2 Admin", &["*".to_owned()])
                    .await?;
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug)
                 VALUES ($1, $2, $3, 'admin')",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(owner_id.as_uuid())
            .execute(tx.conn())
            .await?;
            RbacStore::assign_role(&mut tx, owner_id, role, None).await?;
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug)
                 VALUES ($1, $2, $3, 'member')",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(peer_id.as_uuid())
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }

        let owner = token(&pool, tenant, owner_id).await?;
        let peer = token(&pool, tenant, peer_id).await?;
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            ..AppState::default()
        });
        Ok(Some(Self {
            app,
            pool,
            tenant,
            owner,
            owner_id: owner_id.as_uuid(),
            peer,
            peer_id: peer_id.as_uuid(),
            peer_email,
        }))
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> TestResult<(StatusCode, String)> {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))?;
        let res = self.app.clone().oneshot(req).await?;
        let status = res.status();
        let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
        Ok((status, text))
    }

    async fn json(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
        expected: StatusCode,
    ) -> TestResult<Value> {
        let (status, text) = self.call(method.clone(), path, token, body).await?;
        assert_eq!(status, expected, "{method} {path}: {text}");
        if text.is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&text)?)
    }

    async fn create_kb(&self, name: &str) -> TestResult<Uuid> {
        let kb = self
            .json(
                Method::POST,
                "/v1/kb",
                &self.owner,
                Some(json!({ "name": name })),
                StatusCode::CREATED,
            )
            .await?;
        Ok(serde_json::from_value(
            kb.get("id").cloned().ok_or("missing kb id")?,
        )?)
    }

    /// Pastes a document; returns the whole DTO so duplicate flags can be asserted.
    async fn paste(&self, kb_id: Uuid, body: Value) -> TestResult<Value> {
        self.json(
            Method::POST,
            &format!("/v1/kb/{kb_id}/documents"),
            &self.owner,
            Some(body),
            StatusCode::CREATED,
        )
        .await
    }

    async fn upload(
        &self,
        kb_id: Uuid,
        filename: &str,
        content: &str,
        acl: Vec<String>,
    ) -> TestResult<Uuid> {
        let doc = self
            .json(
                Method::POST,
                &format!("/v1/kb/{kb_id}/upload"),
                &self.owner,
                Some(json!({
                    "filename": filename,
                    "dataBase64": BASE64.encode(content.as_bytes()),
                    "title": filename,
                    "aclPrincipals": acl,
                })),
                StatusCode::CREATED,
            )
            .await?;
        Ok(serde_json::from_value(
            doc.get("id").cloned().ok_or("missing doc id")?,
        )?)
    }

    async fn search(&self, token: &str, kb_id: Uuid, query: &str) -> TestResult<Value> {
        self.json(
            Method::POST,
            "/v1/kb/search",
            token,
            Some(json!({ "query": query, "kbIds": [kb_id] })),
            StatusCode::OK,
        )
        .await
    }

    async fn grant_view(&self, kb_id: Uuid, email: &str) -> TestResult<()> {
        self.json(
            Method::POST,
            &format!("/v1/kb/{kb_id}/grants"),
            &self.owner,
            Some(json!({
                "principalKind": "user",
                "email": email,
                "accessLevel": "view"
            })),
            StatusCode::OK,
        )
        .await?;
        Ok(())
    }

    async fn revoke_grant(&self, kb_id: Uuid, principal_id: Uuid) -> TestResult<()> {
        self.json(
            Method::DELETE,
            &format!("/v1/kb/{kb_id}/grants/{principal_id}"),
            &self.owner,
            None,
            StatusCode::NO_CONTENT,
        )
        .await?;
        Ok(())
    }

    async fn doc_count(&self, kb_id: Uuid) -> TestResult<usize> {
        let page = self
            .json(
                Method::GET,
                &format!("/v1/kb/{kb_id}/documents"),
                &self.owner,
                None,
                StatusCode::OK,
            )
            .await?;
        Ok(arr(&page, "data")?.len())
    }
}

async fn token(pool: &DbPool, tenant: TenantId, user: UserId) -> TestResult<String> {
    Ok(
        SessionService::issue_bearer_session(pool, tenant, user, ClientKind::Mobile, "ios")
            .await?
            .access_token,
    )
}

fn arr(value: &Value, key: &str) -> TestResult<Vec<Value>> {
    Ok(value
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("missing array {key}"))?
        .clone())
}

fn str_of<'a>(value: &'a Value, key: &str) -> TestResult<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing string {key}").into())
}

fn uuid_of(value: &Value, key: &str) -> TestResult<Uuid> {
    Ok(Uuid::parse_str(str_of(value, key)?)?)
}

/// Search must hand back a receipt id; a citation without one cannot be verified later.
async fn first_evidence_id(f: &Fx, token: &str, kb_id: Uuid, query: &str) -> TestResult<Uuid> {
    let hits = arr(&f.search(token, kb_id, query).await?, "hits")?;
    let first = hits.first().ok_or("expected at least one hit")?;
    uuid_of(first, "evidenceId")
}

#[tokio::test]
async fn evidence_receipts_follow_the_live_kb_grant_and_document_acl() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let kb_id = f.create_kb("Evidence KB").await?;
    f.paste(
        kb_id,
        json!({
            "title": "Atlas summary",
            "contentText": "Project Atlas merges in March with a 40 page budget.",
        }),
    )
    .await?;
    // Restricted document: only the owner is on its ACL.
    let restricted = f
        .upload(
            kb_id,
            "restricted.txt",
            "Secret merger terms withheld from the wider team.",
            vec![format!("user:{}", f.owner_id)],
        )
        .await?;

    // --- Positive control: the owner can verify their own citation, quote and page included.
    let open_id = first_evidence_id(&f, &f.owner, kb_id, "Atlas").await?;
    let detail = f
        .json(
            Method::GET,
            &format!("/v1/evidence/{open_id}"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(uuid_of(&detail, "kbId")?, kb_id);
    assert_eq!(detail.get("pageNumber").and_then(Value::as_i64), Some(1));
    assert!(
        str_of(&detail, "quote")?.to_lowercase().contains("atlas"),
        "{detail}"
    );
    assert_eq!(str_of(&detail, "kind")?, "chunk");
    assert!(
        detail
            .get("pageText")
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains("Atlas")),
        "pageText must be re-derived from the live document: {detail}"
    );

    // --- The peer holds no KB grant: the cached quote must not leak.
    f.json(
        Method::GET,
        &format!("/v1/evidence/{open_id}"),
        &f.peer,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;

    // --- Positive control for the peer's denial: with a View grant the same id resolves.
    f.grant_view(kb_id, &f.peer_email).await?;
    f.json(
        Method::GET,
        &format!("/v1/evidence/{open_id}"),
        &f.peer,
        None,
        StatusCode::OK,
    )
    .await?;

    // --- Document ACL: the KB grant is not enough for a document the peer is not on.
    let restricted_id = first_evidence_id(&f, &f.owner, kb_id, "merger").await?;
    f.json(
        Method::GET,
        &format!("/v1/evidence/{restricted_id}"),
        &f.owner,
        None,
        StatusCode::OK,
    )
    .await?;
    f.json(
        Method::GET,
        &format!("/v1/evidence/{restricted_id}"),
        &f.peer,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    let restricted_str = restricted.to_string();
    let peer_docs = arr(
        &f.json(
            Method::GET,
            &format!("/v1/kb/{kb_id}/documents"),
            &f.peer,
            None,
            StatusCode::OK,
        )
        .await?,
        "data",
    )?;
    assert!(
        peer_docs
            .iter()
            .all(|doc| doc.get("id").and_then(Value::as_str) != Some(restricted_str.as_str())),
        "{peer_docs:?}"
    );

    // --- Revocation takes the receipt away again, with no cache anywhere in between.
    f.revoke_grant(kb_id, f.peer_id).await?;
    f.json(
        Method::GET,
        &format!("/v1/evidence/{open_id}"),
        &f.peer,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    // The owner is unaffected by the peer's revocation (the check is per caller, not global).
    f.json(
        Method::GET,
        &format!("/v1/evidence/{open_id}"),
        &f.owner,
        None,
        StatusCode::OK,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn version_timeline_diagnostics_dedupe_reindex_and_outbox() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let kb_id = f.create_kb("Timeline KB").await?;
    let v1 = f
        .paste(
            kb_id,
            json!({
                "title": "Travel policy",
                "contentText": "Rail reimbursement needs receipts. Version one.",
                "docKey": "travel-policy",
                "docVersion": "v1",
                "effectiveFrom": "2024-01-01T00:00:00Z",
            }),
        )
        .await?;
    let v1_id = uuid_of(&v1, "id")?;
    let v2 = f
        .paste(
            kb_id,
            json!({
                "title": "Travel policy",
                "contentText": "Rail reimbursement needs receipts and a cost centre. Version two.",
                "docKey": "travel-policy",
                "docVersion": "v2",
                "effectiveFrom": "2025-01-01T00:00:00Z",
            }),
        )
        .await?;
    assert!(
        v2.get("duplicateOfDocId").is_none_or(Value::is_null),
        "distinct content must not be flagged as a duplicate: {v2}"
    );

    // --- Timeline: both versions share `docKey`, newest `effectiveFrom` first.
    let timeline = f
        .json(
            Method::GET,
            &format!("/v1/kb/{kb_id}/documents/{v1_id}/versions"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(str_of(&timeline, "docKey")?, "travel-policy");
    let versions = arr(&timeline, "versions")?;
    assert_eq!(versions.len(), 2, "{timeline}");
    let newest = versions.first().ok_or("missing newest version")?;
    let oldest = versions.get(1).ok_or("missing oldest version")?;
    assert_eq!(str_of(newest, "docVersion")?, "v2");
    assert_eq!(str_of(oldest, "docVersion")?, "v1");

    // --- SHA-256 dedupe: the exact bytes of v1 again point at the original.
    let duplicate = f
        .paste(
            kb_id,
            json!({
                "title": "Travel policy copy",
                "contentText": "Rail reimbursement needs receipts. Version one.",
            }),
        )
        .await?;
    assert_eq!(
        uuid_of(&duplicate, "duplicateOfDocId")?,
        v1_id,
        "{duplicate}"
    );
    assert_eq!(
        str_of(&duplicate, "contentSha256")?.len(),
        64,
        "content hash must be a hex SHA-256: {duplicate}"
    );

    let diagnostics = f
        .json(
            Method::GET,
            &format!("/v1/kb/{kb_id}/diagnostics"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        diagnostics.get("totalDocuments").and_then(Value::as_i64),
        Some(3)
    );
    assert_eq!(
        diagnostics.get("readyDocuments").and_then(Value::as_i64),
        Some(3)
    );
    assert!(
        diagnostics
            .get("duplicateDocuments")
            .and_then(Value::as_i64)
            .is_some_and(|n| n >= 1),
        "{diagnostics}"
    );
    assert_eq!(str_of(&diagnostics, "backendKind")?, "local");

    // --- Reindex: the local backend only has to prove the document is ready again.
    let reindexed = f
        .json(
            Method::POST,
            &format!("/v1/kb/{kb_id}/documents/{v1_id}/reindex"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(str_of(&reindexed, "status")?, "ready");
    assert_eq!(uuid_of(&reindexed, "id")?, v1_id);

    // --- Outbox: a queued remote deletion is drained by reconcile.
    {
        // Committed through a real tenant transaction: an uncommitted insert would be rolled back
        // on drop and the assertion below would pass against an empty table.
        let mut tx = f
            .pool
            .begin_tenant(f.tenant, Some(UserId::from_uuid(f.owner_id)))
            .await?;
        sqlx::query(
            "INSERT INTO kb_deletion_outbox
               (id, tenant_id, resource_kind, local_id, kb_id, external_kb_id, external_doc_id,
                attempts)
             VALUES ($1, $2, 'document', $3, $4, 'remote-kb-0001', 'remote-doc-0001', 3)",
        )
        .bind(Uuid::now_v7())
        .bind(f.tenant.as_uuid())
        .bind(Uuid::now_v7())
        .bind(kb_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let pending = f
        .json(
            Method::GET,
            &format!("/v1/kb/{kb_id}/diagnostics"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        pending
            .get("pendingOutboxDeletions")
            .and_then(Value::as_i64),
        Some(1),
        "{pending}"
    );

    let reconciled = f
        .json(
            Method::POST,
            &format!("/v1/kb/{kb_id}/reconcile"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(reconciled.get("processed").and_then(Value::as_i64), Some(1));
    assert_eq!(reconciled.get("succeeded").and_then(Value::as_i64), Some(1));
    assert_eq!(reconciled.get("remaining").and_then(Value::as_i64), Some(0));

    // A peer without a grant must never be able to read the timeline or drain the outbox.
    f.json(
        Method::GET,
        &format!("/v1/kb/{kb_id}/documents/{v1_id}/versions"),
        &f.peer,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    f.json(
        Method::POST,
        &format!("/v1/kb/{kb_id}/reconcile"),
        &f.peer,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn connectors_sync_idempotently_and_require_edit_access() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let kb_id = f.create_kb("Corpus KB").await?;
    f.paste(
        kb_id,
        json!({
            "title": "Existing entry",
            "contentText": "Existing corpus entry about onboarding.",
        }),
    )
    .await?;

    let connector = f
        .json(
            Method::POST,
            &format!("/v1/kb/{kb_id}/connectors"),
            &f.owner,
            Some(json!({
                "kind": "url_crawl",
                "name": "  Handbook crawl  ",
                "configJson": { "url": "https://example.test/handbook" },
                "scheduleCron": "0 * * * *",
            })),
            StatusCode::CREATED,
        )
        .await?;
    let connector_id = uuid_of(&connector, "id")?;
    assert_eq!(str_of(&connector, "name")?, "Handbook crawl");
    assert_eq!(str_of(&connector, "status")?, "idle");

    // Rejected shapes: unknown kind, blank name, non-object config.
    f.json(
        Method::POST,
        &format!("/v1/kb/{kb_id}/connectors"),
        &f.owner,
        Some(json!({ "kind": "ftp", "name": "Nope" })),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    f.json(
        Method::POST,
        &format!("/v1/kb/{kb_id}/connectors"),
        &f.owner,
        Some(json!({ "kind": "git_repo", "name": "   " })),
        StatusCode::BAD_REQUEST,
    )
    .await?;

    // --- One new item + one duplicate of the pasted document.
    let sync_body = json!({
        "idempotencyKey": "sync-run-0001",
        "items": [
            {
                "title": "Onboarding checklist",
                "filename": "onboarding.md",
                "contentText": "New hire onboarding checklist with day one tasks.",
                "docKey": "onboarding",
                "docVersion": "v1"
            },
            {
                "title": "Existing entry",
                "contentText": "Existing corpus entry about onboarding."
            }
        ]
    });
    let run = f
        .json(
            Method::POST,
            &format!("/v1/kb/{kb_id}/connectors/{connector_id}/sync"),
            &f.owner,
            Some(sync_body.clone()),
            StatusCode::OK,
        )
        .await?;
    let run_id = uuid_of(&run, "id")?;
    assert_eq!(run.get("itemsTotal").and_then(Value::as_i64), Some(2));
    assert_eq!(run.get("itemsIndexed").and_then(Value::as_i64), Some(1));
    assert_eq!(run.get("itemsDeduped").and_then(Value::as_i64), Some(1));
    assert_eq!(run.get("itemsFailed").and_then(Value::as_i64), Some(0));
    assert_eq!(str_of(&run, "status")?, "completed");
    let after_first = f.doc_count(kb_id).await?;
    assert_eq!(after_first, 2);

    // --- Replay: same run, no extra documents.
    let replay = f
        .json(
            Method::POST,
            &format!("/v1/kb/{kb_id}/connectors/{connector_id}/sync"),
            &f.owner,
            Some(sync_body),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        uuid_of(&replay, "id")?,
        run_id,
        "replay must return the same run"
    );
    assert_eq!(
        f.doc_count(kb_id).await?,
        after_first,
        "replay indexed nothing"
    );

    let runs = f
        .json(
            Method::GET,
            &format!("/v1/kb/{kb_id}/connectors/{connector_id}/runs"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(arr(&runs, "data")?.len(), 1, "{runs}");

    // --- A viewer may read the connector list but never create or sync.
    f.grant_view(kb_id, &f.peer_email).await?;
    let peer_view = f
        .json(
            Method::GET,
            &format!("/v1/kb/{kb_id}/connectors"),
            &f.peer,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(arr(&peer_view, "data")?.len(), 1);
    f.json(
        Method::POST,
        &format!("/v1/kb/{kb_id}/connectors"),
        &f.peer,
        Some(json!({ "kind": "s3_bucket", "name": "Peer bucket" })),
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.json(
        Method::POST,
        &format!("/v1/kb/{kb_id}/connectors/{connector_id}/sync"),
        &f.peer,
        Some(json!({ "items": [] })),
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.json(
        Method::DELETE,
        &format!("/v1/kb/{kb_id}/connectors/{connector_id}"),
        &f.peer,
        None,
        StatusCode::FORBIDDEN,
    )
    .await?;

    // --- Delete: 204, then the list is empty and a second delete is a 404.
    f.json(
        Method::DELETE,
        &format!("/v1/kb/{kb_id}/connectors/{connector_id}"),
        &f.owner,
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    let empty = f
        .json(
            Method::GET,
            &format!("/v1/kb/{kb_id}/connectors"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(arr(&empty, "data")?.len(), 0);
    f.json(
        Method::DELETE,
        &format!("/v1/kb/{kb_id}/connectors/{connector_id}"),
        &f.owner,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    Ok(())
}
