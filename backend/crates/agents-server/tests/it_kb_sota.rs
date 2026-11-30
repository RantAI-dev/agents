//! Live PostgreSQL 18 tests for Knowledge Wave 1: document ACL isolation, the `page_count`
//! availability cap, KB rename, and viewing-sharing grants.
//!
//! Each negative assertion is paired with the owner/positive control it hides behind, so a broken
//! route fails here instead of passing every denial it can produce.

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
    owner: String,
    owner_id: Uuid,
    peer: String,
    peer_id: Uuid,
    peer_email: String,
    outsider: String,
    org_unit_id: Uuid,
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
        let pool = DbPool::connect(&app_url, 4).await?;
        let tenant = TenantId::new();
        let other = TenantId::new();
        let owner_id = UserId::new();
        let peer_id = UserId::new();
        let outsider = UserId::new();
        let peer_email = format!("kb-sota-{peer_id}@example.test");

        for id in [tenant, other] {
            sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'KB SOTA')")
                .bind(id.as_uuid())
                .bind(format!("kb-sota-{id}"))
                .execute(migrator.raw_pool())
                .await?;
        }
        for (user, email) in [
            (owner_id, format!("kb-sota-{owner_id}@example.test")),
            (peer_id, peer_email.clone()),
            (outsider, format!("kb-sota-{outsider}@example.test")),
        ] {
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'KB SOTA')")
                .bind(user.as_uuid())
                .bind(email)
                .execute(migrator.raw_pool())
                .await?;
        }
        for (tenant_id, users) in [(tenant, vec![owner_id, peer_id]), (other, vec![outsider])] {
            let mut tx = pool.begin_tenant(tenant_id, None).await?;
            let role = RbacStore::create_role(&mut tx, "admin", "KB SOTA Admin", &["*".to_owned()])
                .await?;
            for user in users {
                sqlx::query(
                    "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug)
                     VALUES ($1, $2, $3, 'admin')",
                )
                .bind(Uuid::now_v7())
                .bind(tenant_id.as_uuid())
                .bind(user.as_uuid())
                .execute(tx.conn())
                .await?;
                RbacStore::assign_role(&mut tx, user, role, None).await?;
            }
            tx.commit().await?;
        }

        // One real org unit so an `org_unit` grant has a label and an ancestor chain.
        let org_unit_id = Uuid::now_v7();
        {
            let mut tx = pool.begin_tenant(tenant, Some(owner_id)).await?;
            sqlx::query(
                "INSERT INTO org_units (id, tenant_id, name) VALUES ($1, $2, 'Engineering')",
            )
            .bind(org_unit_id)
            .bind(tenant.as_uuid())
            .execute(tx.conn())
            .await?;
            sqlx::query(
                "INSERT INTO org_unit_closure (tenant_id, ancestor_id, descendant_id, depth)
                 VALUES ($1, $2, $2, 0)",
            )
            .bind(tenant.as_uuid())
            .bind(org_unit_id)
            .execute(tx.conn())
            .await?;
            sqlx::query(
                "INSERT INTO org_unit_members (tenant_id, org_unit_id, user_id)
                 VALUES ($1, $2, $3)",
            )
            .bind(tenant.as_uuid())
            .bind(org_unit_id)
            .bind(peer_id.as_uuid())
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }

        let owner = token(&pool, tenant, owner_id).await?;
        let peer = token(&pool, tenant, peer_id).await?;
        let outsider = token(&pool, other, outsider).await?;
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            ..AppState::default()
        });
        Ok(Some(Self {
            app,
            owner,
            owner_id: owner_id.as_uuid(),
            peer,
            peer_id: peer_id.as_uuid(),
            peer_email,
            outsider,
            org_unit_id,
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

    async fn upload(
        &self,
        kb_id: Uuid,
        filename: &str,
        content: &str,
        acl: Option<Vec<String>>,
    ) -> TestResult<Uuid> {
        let payload = json!({
            "filename": filename,
            "dataBase64": BASE64.encode(content.as_bytes()),
            "title": filename,
            "aclPrincipals": acl.unwrap_or_default(),
        });
        let doc = self
            .json(
                Method::POST,
                &format!("/v1/kb/{kb_id}/upload"),
                &self.owner,
                Some(payload),
                StatusCode::CREATED,
            )
            .await?;
        Ok(serde_json::from_value(
            doc.get("id").cloned().ok_or("missing doc id")?,
        )?)
    }

    async fn grant(
        &self,
        kb_id: Uuid,
        token: &str,
        body: Value,
        expected: StatusCode,
    ) -> TestResult<Value> {
        self.json(
            Method::POST,
            &format!("/v1/kb/{kb_id}/grants"),
            token,
            Some(body),
            expected,
        )
        .await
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

/// Fetches one KB from `GET /v1/kb` so the test asserts the same DTO the SPA consumes.
fn kb_entry(page: &Value, kb_id: Uuid) -> TestResult<Value> {
    let wanted = kb_id.to_string();
    arr(page, "data")?
        .into_iter()
        .find(|kb| kb.get("id").and_then(Value::as_str) == Some(wanted.as_str()))
        .ok_or_else(|| format!("kb {wanted} missing from list").into())
}

#[tokio::test]
async fn document_acl_hides_restricted_documents_from_view_grantees() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let kb_id = f.create_kb("ACL KB").await?;
    let restricted = f
        .upload(
            kb_id,
            "restricted.txt",
            "Secret merger terms for Project Atlas.\n\nDo not circulate.",
            Some(vec![format!("user:{}", f.owner_id)]),
        )
        .await?;
    let shared = f
        .upload(
            kb_id,
            "shared.txt",
            "Public travel policy: rail reimbursement needs receipts.\n\nApproved.",
            None,
        )
        .await?;

    // Owner sees both documents and can open the restricted one.
    let owner_list = f
        .json(
            Method::GET,
            &format!("/v1/kb/{kb_id}/documents"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(arr(&owner_list, "data")?.len(), 2);
    f.json(
        Method::GET,
        &format!("/v1/kb/{kb_id}/documents/{restricted}"),
        &f.owner,
        None,
        StatusCode::OK,
    )
    .await?;
    let owner_search = f
        .json(
            Method::POST,
            "/v1/kb/search",
            &f.owner,
            Some(json!({ "query": "merger", "kbIds": [kb_id] })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(arr(&owner_search, "hits")?.len(), 1);

    // A teammate holding only `View` on the KB sees the shared document but never the restricted
    // one: not in the list, not on detail (404), not in local FTS.
    f.grant(
        kb_id,
        &f.owner,
        json!({
            "principalKind": "user",
            "email": f.peer_email,
            "accessLevel": "view"
        }),
        StatusCode::OK,
    )
    .await?;
    let peer_list = f
        .json(
            Method::GET,
            &format!("/v1/kb/{kb_id}/documents"),
            &f.peer,
            None,
            StatusCode::OK,
        )
        .await?;
    let peer_docs = arr(&peer_list, "data")?;
    assert_eq!(peer_docs.len(), 1, "{peer_docs:?}");
    let shared_str = shared.to_string();
    assert_eq!(
        peer_docs
            .first()
            .and_then(|doc| doc.get("id"))
            .and_then(Value::as_str),
        Some(shared_str.as_str())
    );
    f.json(
        Method::GET,
        &format!("/v1/kb/{kb_id}/documents/{restricted}"),
        &f.peer,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    f.json(
        Method::GET,
        &format!("/v1/kb/{kb_id}/documents/{restricted}/content"),
        &f.peer,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    let peer_search = f
        .json(
            Method::POST,
            "/v1/kb/search",
            &f.peer,
            Some(json!({ "query": "merger", "kbIds": [kb_id] })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(arr(&peer_search, "hits")?.len(), 0, "{peer_search}");
    // The shared document is still searchable for the peer (positive control for the FTS filter).
    let peer_shared = f
        .json(
            Method::POST,
            "/v1/kb/search",
            &f.peer,
            Some(json!({ "query": "reimbursement", "kbIds": [kb_id] })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(arr(&peer_shared, "hits")?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn page_count_cap_rejects_oversized_documents() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let kb_id = f.create_kb("Pages KB").await?;
    let path = format!("/v1/kb/{kb_id}/documents");
    f.json(
        Method::POST,
        &path,
        &f.owner,
        Some(json!({
            "title": "Too long",
            "contentText": "page budget overflow",
            "pageCount": 2001
        })),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    // Boundary control: 2000 pages is still accepted.
    let at_cap = f
        .json(
            Method::POST,
            &path,
            &f.owner,
            Some(json!({
                "title": "At cap",
                "contentText": "page budget boundary",
                "pageCount": 2000
            })),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(at_cap.get("pageCount").and_then(Value::as_i64), Some(2000));
    Ok(())
}

#[tokio::test]
async fn kb_rename_and_grants_follow_view_edit_admin_levels() -> TestResult {
    let Some(f) = Fx::new().await? else {
        return Ok(());
    };
    let kb_id = f.create_kb("Original").await?;
    let kb_path = format!("/v1/kb/{kb_id}");

    // Owner control: the rename endpoint works and reports ownership capabilities.
    let renamed = f
        .json(
            Method::PATCH,
            &kb_path,
            &f.owner,
            Some(json!({ "name": "Renamed", "description": "Wave 1" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(renamed.get("name").and_then(Value::as_str), Some("Renamed"));
    assert_eq!(
        renamed.get("description").and_then(Value::as_str),
        Some("Wave 1")
    );
    assert_eq!(
        renamed.get("ownedByMe").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(renamed.get("canEdit").and_then(Value::as_bool), Some(true));
    assert_eq!(
        renamed.get("canManageAccess").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        renamed.get("visibility").and_then(Value::as_str),
        Some("private")
    );

    // A `View` grantee may read the KB and its grants but can never mutate or share it.
    f.grant(
        kb_id,
        &f.owner,
        json!({
            "principalKind": "user",
            "email": f.peer_email,
            "accessLevel": "view"
        }),
        StatusCode::OK,
    )
    .await?;
    let peer_page = f
        .json(Method::GET, "/v1/kb", &f.peer, None, StatusCode::OK)
        .await?;
    let peer_view = kb_entry(&peer_page, kb_id)?;
    assert_eq!(
        peer_view.get("canEdit").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        peer_view.get("ownedByMe").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        peer_view.get("visibility").and_then(Value::as_str),
        Some("shared")
    );
    for (method, path, body) in [
        (
            Method::PATCH,
            kb_path.clone(),
            Some(json!({ "name": "Peer rename" })),
        ),
        (Method::DELETE, kb_path.clone(), None),
        (
            Method::POST,
            format!("{kb_path}/grants"),
            Some(json!({
                "principalKind": "tenant",
                "accessLevel": "view"
            })),
        ),
    ] {
        f.json(method.clone(), &path, &f.peer, body, StatusCode::FORBIDDEN)
            .await?;
    }
    f.json(
        Method::GET,
        &format!("{kb_path}/grants"),
        &f.peer,
        None,
        StatusCode::OK,
    )
    .await?;

    // A cross-tenant caller cannot even learn the KB exists.
    for method in [Method::PATCH, Method::DELETE] {
        let body = (method == Method::PATCH).then(|| json!({ "name": "Outsider" }));
        f.json(method, &kb_path, &f.outsider, body, StatusCode::NOT_FOUND)
            .await?;
    }
    f.json(
        Method::GET,
        &format!("{kb_path}/grants"),
        &f.outsider,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;

    // `Edit` unlocks mutation but not sharing; `Admin` unlocks sharing.
    f.grant(
        kb_id,
        &f.owner,
        json!({
            "principalKind": "user",
            "principalId": f.peer_id,
            "accessLevel": "edit"
        }),
        StatusCode::OK,
    )
    .await?;
    let peer_edit = f
        .json(
            Method::PATCH,
            &kb_path,
            &f.peer,
            Some(json!({ "description": "Peer edit" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        peer_edit.get("description").and_then(Value::as_str),
        Some("Peer edit")
    );
    assert_eq!(
        peer_edit.get("canManageAccess").and_then(Value::as_bool),
        Some(false)
    );
    f.json(
        Method::POST,
        &format!("{kb_path}/grants"),
        &f.peer,
        Some(json!({ "principalKind": "tenant", "accessLevel": "view" })),
        StatusCode::FORBIDDEN,
    )
    .await?;

    // Org-unit and tenant grants resolve their labels and flip the visibility summary.
    let unit_grant = f
        .grant(
            kb_id,
            &f.owner,
            json!({
                "principalKind": "org_unit",
                "principalId": f.org_unit_id,
                "accessLevel": "view"
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        unit_grant.get("label").and_then(Value::as_str),
        Some("Engineering")
    );
    let tenant_grant = f
        .grant(
            kb_id,
            &f.owner,
            json!({ "principalKind": "tenant", "accessLevel": "view" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        tenant_grant.get("label").and_then(Value::as_str),
        Some("Everyone in workspace")
    );
    let grants = f
        .json(
            Method::GET,
            &format!("{kb_path}/grants"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    let entries = arr(&grants, "data")?;
    let kinds: Vec<&str> = entries
        .iter()
        .filter_map(|entry| entry.get("principalKind").and_then(Value::as_str))
        .collect();
    assert!(kinds.contains(&"user"), "{kinds:?}");
    assert!(kinds.contains(&"org_unit"), "{kinds:?}");
    assert!(kinds.contains(&"tenant"), "{kinds:?}");
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.get("isOwner").and_then(Value::as_bool) == Some(true))
            .count(),
        1
    );
    let owner_page = f
        .json(Method::GET, "/v1/kb", &f.owner, None, StatusCode::OK)
        .await?;
    let shared = kb_entry(&owner_page, kb_id)?;
    assert_eq!(
        shared.get("visibility").and_then(Value::as_str),
        Some("workspace")
    );

    // The share directory is Admin-only and lists the org unit for pickers.
    let directory = f
        .json(
            Method::GET,
            &format!("{kb_path}/share-directory"),
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert!(
        arr(&directory, "data")?
            .iter()
            .any(|entry| entry.get("kind").and_then(Value::as_str) == Some("org_unit")),
        "{directory}"
    );

    // Revoking a grant works; revoking the owner is refused.
    f.json(
        Method::DELETE,
        &format!("{kb_path}/grants/{}", f.org_unit_id),
        &f.owner,
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    f.json(
        Method::DELETE,
        &format!("{kb_path}/grants/{}", f.owner_id),
        &f.owner,
        None,
        StatusCode::BAD_REQUEST,
    )
    .await?;

    // Deleting the KB removes it from everyone's list; the peer's cached session drops it.
    f.json(
        Method::DELETE,
        &kb_path,
        &f.owner,
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    let peer_kbs = f
        .json(Method::GET, "/v1/kb", &f.peer, None, StatusCode::OK)
        .await?;
    assert!(
        !arr(&peer_kbs, "data")?
            .iter()
            .any(|kb| kb.get("id").and_then(Value::as_str) == Some(kb_id.to_string().as_str())),
        "{peer_kbs}"
    );
    Ok(())
}
