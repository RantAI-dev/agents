//! R1c: email invites pin one immutable Prism version for content and comments, and guest
//! comment views no longer expose workspace authors' ids and emails.
use crate::common::*;

use std::error::Error;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_mcp::jcs::sha256_hex;
use agents_server::routes_prisms_billing::dto::{PrismDto, PrismGrantDto};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

fn request(
    method: Method,
    uri: impl AsRef<str>,
    token: Option<&str>,
    body: Option<Value>,
) -> Result<Request<Body>, Box<dyn Error>> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri.as_ref())
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let bytes = body
        .map(|value| serde_json::to_vec(&value))
        .transpose()?
        .unwrap_or_default();
    Ok(builder.body(Body::from(bytes))?)
}

async fn text_of(response: Response) -> Result<String, Box<dyn Error>> {
    let bytes = response.into_body().collect().await?.to_bytes();
    Ok(String::from_utf8(bytes.to_vec())?)
}

struct Fx {
    migrator: DbPool,
    app: Router,
    tenant: TenantId,
    owner: UserId,
    owner_email: String,
    tok: String,
}

impl Fx {
    async fn new() -> Result<Option<Self>, Box<dyn Error>> {
        let Some((migrator_url, app_url)) = pg_urls() else {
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
        let owner = UserId::new();
        let owner_email = format!("owner-{}@invite-scope.local", owner.as_uuid().simple());
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Invite Scope')")
            .bind(tenant.as_uuid())
            .bind(format!("invite-scope-{}", tenant.as_uuid().simple()))
            .execute(migrator.raw_pool())
            .await?;
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Member Owner')")
            .bind(owner.as_uuid())
            .bind(&owner_email)
            .execute(migrator.raw_pool())
            .await?;
        {
            let mut tx = migrator.begin_tenant(tenant, Some(owner)).await?;
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
                 VALUES ($1, $2, $3, 'admin', 'active')",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(owner.as_uuid())
            .execute(tx.conn())
            .await?;
            let role_id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
                 VALUES ($1, $2, 'admin', 'Admin', ARRAY['*'])",
            )
            .bind(role_id)
            .bind(tenant.as_uuid())
            .execute(tx.conn())
            .await?;
            sqlx::query(
                "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(owner.as_uuid())
            .bind(role_id)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let tok =
            SessionService::issue_bearer_session(&pool, tenant, owner, ClientKind::Mobile, "test")
                .await?
                .access_token;
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool),
            ..AppState::default()
        });
        Ok(Some(Self {
            migrator,
            app,
            tenant,
            owner,
            owner_email,
            tok,
        }))
    }

    async fn call(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let response = self
            .app
            .clone()
            .oneshot(request(method, uri, token, body)?)
            .await?;
        let status = response.status();
        let text = text_of(response).await?;
        let value = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text)?
        };
        Ok((status, value))
    }

    async fn html(&self, uri: &str) -> Result<String, Box<dyn Error>> {
        let response = self
            .app
            .clone()
            .oneshot(request(Method::GET, uri, None, None)?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        text_of(response).await
    }

    async fn create_prism(&self, body: &str) -> Result<PrismDto, Box<dyn Error>> {
        let (status, value) = self
            .call(
                Method::POST,
                "/v1/prisms",
                Some(&self.tok),
                Some(json!({
                    "kind": "html",
                    "title": "Invite Scope Prism",
                    "entryFile": "index.html",
                    "bodyContent": body,
                    "files": [{
                        "path": "index.html",
                        "contentType": "text/html",
                        "sizeBytes": body.len(),
                        "sha256Hex": sha256_hex(body),
                    }]
                })),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(serde_json::from_value(value)?)
    }

    async fn add_version(
        &self,
        prism_id: Uuid,
        body: &str,
        base: i32,
    ) -> Result<(), Box<dyn Error>> {
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/versions"),
                Some(&self.tok),
                Some(json!({ "bodyContent": body, "expectedBaseVersion": base })),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(())
    }

    async fn comment(
        &self,
        prism_id: Uuid,
        version: i32,
        body: &str,
    ) -> Result<Uuid, Box<dyn Error>> {
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/comments"),
                Some(&self.tok),
                Some(json!({ "body": body, "version": version })),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        value
            .get("id")
            .and_then(Value::as_str)
            .ok_or("missing comment id")?
            .parse()
            .map_err(Into::into)
    }

    async fn invite(
        &self,
        prism_id: Uuid,
        email: &str,
        version: Option<i32>,
    ) -> Result<(PrismGrantDto, String), Box<dyn Error>> {
        let mut body = json!({
            "principalKind": "user",
            "email": email,
            "accessLevel": "view",
        });
        if let Some(version) = version
            && let Some(map) = body.as_object_mut()
        {
            map.insert("version".to_owned(), json!(version));
        }
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/grants"),
                Some(&self.tok),
                Some(body),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        let grant: PrismGrantDto = serde_json::from_value(value)?;
        let url = grant
            .invite_url
            .as_deref()
            .ok_or("missing inviteUrl")?
            .to_owned();
        let token = url
            .rsplit("/s/invite/")
            .next()
            .filter(|s| !s.is_empty() && *s != url)
            .ok_or("inviteUrl did not contain /s/invite/<token>")?
            .to_owned();
        Ok((grant, token))
    }
}

fn comment_data(list: &Value) -> Result<&Vec<Value>, Box<dyn Error>> {
    list.get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "response has no data array".into())
}

#[tokio::test]
async fn prism_invite_scope_pins_version_and_hides_workspace_authors() -> Result<(), Box<dyn Error>>
{
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let guest_email = "guest-scope@external.example";
    let prism = fx.create_prism("<h1>V1-ONLY-SECRET-TEXT</h1>").await?;
    fx.add_version(prism.id, "<h1>V2-ONLY-SECRET-TEXT</h1>", 1)
        .await?;
    let v1_comment = fx.comment(prism.id, 1, "v1 member note").await?;
    let v2_comment = fx.comment(prism.id, 2, "v2 member note").await?;

    // A requested version that does not exist is refused with a field error.
    let (status, error) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/grants", prism.id),
            Some(&fx.tok),
            Some(json!({
                "principalKind": "user",
                "email": "bad-version@external.example",
                "accessLevel": "view",
                "version": 99
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(
        error.pointer("/error/code").and_then(Value::as_str),
        Some("invalid_request")
    );
    assert_eq!(
        error
            .pointer("/error/errors/0/field")
            .and_then(Value::as_str),
        Some("/version")
    );

    let (_invite, token) = fx.invite(prism.id, guest_email, Some(1)).await?;

    let html = fx.html(&format!("/s/invite/{token}")).await?;
    assert!(html.contains("V1-ONLY-SECRET-TEXT"), "{html}");
    assert!(!html.contains("V2-ONLY-SECRET-TEXT"), "{html}");
    assert!(html.contains("v1"), "{html}");

    let (status, list) = fx
        .call(
            Method::GET,
            &format!("/s/invite/{token}/comments"),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{list}");
    let data = comment_data(&list)?;
    assert_eq!(data.len(), 1, "only the invited version's comments: {list}");
    let first = data.first().ok_or("missing v1 comment")?;
    assert_eq!(
        first.get("id").and_then(Value::as_str),
        Some(v1_comment.to_string().as_str())
    );
    assert_eq!(first.get("version").and_then(Value::as_i64), Some(1));
    assert_eq!(
        first.get("authorLabel").and_then(Value::as_str),
        Some("Member Owner")
    );
    assert!(first.get("authorEmail").is_none(), "{list}");
    assert!(first.get("authorUserId").is_none(), "{list}");
    let raw_list = list.to_string();
    assert!(!raw_list.contains(&fx.owner_email), "{raw_list}");
    assert!(
        !raw_list.contains(&fx.owner.as_uuid().to_string()),
        "{raw_list}"
    );

    // The guest cannot reply to the other version's thread.
    let (status, refused) = fx
        .call(
            Method::POST,
            &format!("/s/invite/{token}/comments"),
            None,
            Some(json!({
                "body": "reply on v2 must be refused",
                "parentId": v2_comment
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{refused}");
    let (_, list) = fx
        .call(
            Method::GET,
            &format!("/s/invite/{token}/comments"),
            None,
            None,
        )
        .await?;
    assert_eq!(comment_data(&list)?.len(), 1, "{list}");

    // Replying to the invited version's thread works and stamps the invite's version.
    let (status, reply) = fx
        .call(
            Method::POST,
            &format!("/s/invite/{token}/comments"),
            None,
            Some(json!({
                "body": "guest reply on v1",
                "parentId": v1_comment
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply.get("version").and_then(Value::as_i64), Some(1));
    assert_eq!(
        reply.get("parentId").and_then(Value::as_str),
        Some(v1_comment.to_string().as_str())
    );
    assert_eq!(
        reply.get("authorLabel").and_then(Value::as_str),
        Some("Guest 1")
    );
    assert!(reply.get("authorEmail").is_none(), "{reply}");
    assert!(!reply.to_string().contains(guest_email), "{reply}");
    assert!(reply.get("authorUserId").is_none(), "{reply}");

    let (status, list) = fx
        .call(
            Method::GET,
            &format!("/s/invite/{token}/comments"),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{list}");
    let data = comment_data(&list)?;
    assert_eq!(data.len(), 2, "{list}");
    let own = data
        .iter()
        .find(|c| {
            c.get("id").and_then(Value::as_str)
                == Some(reply.get("id").and_then(Value::as_str).unwrap_or_default())
        })
        .ok_or("guest's own reply missing from list")?;
    assert_eq!(
        own.get("authorLabel").and_then(Value::as_str),
        Some("Guest 1")
    );
    assert!(own.get("authorEmail").is_none(), "{own}");
    assert!(!list.to_string().contains(guest_email), "{list}");
    let raw_list = list.to_string();
    assert!(!raw_list.contains(&fx.owner_email), "{raw_list}");
    assert!(
        !raw_list.contains(&fx.owner.as_uuid().to_string()),
        "{raw_list}"
    );

    // Workspace members still see every version with workspace author identities.
    let (status, member_list) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{}/comments", prism.id),
            Some(&fx.tok),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{member_list}");
    let member_data = comment_data(&member_list)?;
    assert_eq!(member_data.len(), 3, "{member_list}");
    let member_v2 = member_data
        .iter()
        .find(|c| c.get("id").and_then(Value::as_str) == Some(v2_comment.to_string().as_str()))
        .ok_or("missing v2 member comment")?;
    assert_eq!(member_v2.get("version").and_then(Value::as_i64), Some(2));
    assert_eq!(
        member_v2.get("authorEmail").and_then(Value::as_str),
        Some(fx.owner_email.as_str())
    );
    assert_eq!(
        member_v2.get("authorUserId").and_then(Value::as_str),
        Some(fx.owner.as_uuid().to_string().as_str())
    );

    // Re-inviting the same email moves the invite to the newly chosen version.
    let (_reinvite, token_v2) = fx.invite(prism.id, guest_email, Some(2)).await?;
    let html = fx.html(&format!("/s/invite/{token_v2}")).await?;
    assert!(html.contains("V2-ONLY-SECRET-TEXT"), "{html}");
    assert!(!html.contains("V1-ONLY-SECRET-TEXT"), "{html}");
    let (_, list_v2) = fx
        .call(
            Method::GET,
            &format!("/s/invite/{token_v2}/comments"),
            None,
            None,
        )
        .await?;
    let data_v2 = comment_data(&list_v2)?;
    assert_eq!(data_v2.len(), 1, "{list_v2}");
    assert_eq!(
        data_v2
            .first()
            .and_then(|c| c.get("id"))
            .and_then(Value::as_str),
        Some(v2_comment.to_string().as_str())
    );

    Ok(())
}

#[tokio::test]
async fn reinvite_updates_pending_invite_version() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let guest_email = "reinvite-guest@external.example";
    let prism = fx.create_prism("<h1>V1-ONLY-SECRET-TEXT</h1>").await?;
    fx.add_version(prism.id, "<h1>V2-ONLY-SECRET-TEXT</h1>", 1)
        .await?;
    let (_first, token_v1) = fx.invite(prism.id, guest_email, Some(1)).await?;
    let html_v1 = fx.html(&format!("/s/invite/{token_v1}")).await?;
    assert!(html_v1.contains("V1-ONLY-SECRET-TEXT"), "{html_v1}");
    assert!(!html_v1.contains("V2-ONLY-SECRET-TEXT"), "{html_v1}");

    let (second, token_v2) = fx.invite(prism.id, guest_email, Some(2)).await?;
    assert_ne!(token_v1, token_v2, "re-invite rotates the invite token");
    let html_v2 = fx.html(&format!("/s/invite/{token_v2}")).await?;
    assert!(html_v2.contains("V2-ONLY-SECRET-TEXT"), "{html_v2}");
    assert!(!html_v2.contains("V1-ONLY-SECRET-TEXT"), "{html_v2}");

    // Updating the pending invite by id also moves its version.
    let (status, updated) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/grants", prism.id),
            Some(&fx.tok),
            Some(json!({
                "principalKind": "email_invite",
                "principalId": second.principal_id,
                "accessLevel": "edit",
                "version": 1
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let html_back = fx.html(&format!("/s/invite/{token_v2}")).await?;
    assert!(html_back.contains("V1-ONLY-SECRET-TEXT"), "{html_back}");
    assert!(!html_back.contains("V2-ONLY-SECRET-TEXT"), "{html_back}");

    let (status, error) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/grants", prism.id),
            Some(&fx.tok),
            Some(json!({
                "principalKind": "email_invite",
                "principalId": second.principal_id,
                "accessLevel": "edit",
                "version": 77
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(
        error
            .pointer("/error/errors/0/field")
            .and_then(Value::as_str),
        Some("/version")
    );
    Ok(())
}

#[tokio::test]
async fn prism_invite_without_version_defaults_to_newest_valid_version()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.create_prism("<h1>V1-ONLY-SECRET-TEXT</h1>").await?;
    fx.add_version(prism.id, "<h1>V2-NEWEST-VALID-TEXT</h1>", 1)
        .await?;
    fx.add_version(prism.id, "<h1>V3-INVALID-SECRET-TEXT</h1>", 2)
        .await?;
    fx.comment(prism.id, 2, "v2 member note").await?;
    fx.comment(prism.id, 3, "v3 member note").await?;
    {
        let mut tx = fx.migrator.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_versions \
             SET validation_status = 'invalid', validation_diagnostics = '[\"broken\"]', \
                 saved_by_person = false \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 3",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism.id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let (_invite, token) = fx
        .invite(prism.id, "default-guest@external.example", None)
        .await?;
    let html = fx.html(&format!("/s/invite/{token}")).await?;
    assert!(html.contains("V2-NEWEST-VALID-TEXT"), "{html}");
    assert!(!html.contains("V3-INVALID-SECRET-TEXT"), "{html}");
    assert!(!html.contains("V1-ONLY-SECRET-TEXT"), "{html}");
    let (status, list) = fx
        .call(
            Method::GET,
            &format!("/s/invite/{token}/comments"),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{list}");
    let data = comment_data(&list)?;
    assert_eq!(data.len(), 1, "{list}");
    assert_eq!(
        data.first()
            .and_then(|c| c.get("version"))
            .and_then(Value::as_i64),
        Some(2)
    );
    Ok(())
}
