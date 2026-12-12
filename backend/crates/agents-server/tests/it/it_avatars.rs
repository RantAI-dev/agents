//! Avatar uploads end to end over HTTP against real Postgres: my photo, agent photos,
//! magic-byte validation, the access gates (with positive controls beside every denial),
//! draft-state independence, concurrent replacement, and tenant RLS.

use crate::common::*;

use std::error::Error;

use agents_db::DbPool;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{TenantId, UserId};
use agents_server::storage::ObjectStore;
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::http::{Method, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// Minimal valid 1x1 PNG (67 bytes); builders below patch its IHDR dimensions.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e,
    0x44, 0xae, 0x42, 0x60, 0x82,
];

fn png(width: u32, height: u32, total_len: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(TINY_PNG.get(..16).unwrap_or(&[]));
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(TINY_PNG.get(24..).unwrap_or(&[]));
    bytes.resize(total_len.max(bytes.len()), 0xab);
    bytes
}

fn jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = vec![
        0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00, 0xff, 0xc0, 0x00, 0x0b, 0x08,
    ];
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
    bytes
}

fn webp(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&[0u8; 4]);
    bytes.extend_from_slice(b"WEBPVP8X");
    bytes.extend_from_slice(&[10, 0, 0, 0]);
    bytes.extend_from_slice(&[0, 0, 0, 0]);
    let w = (width - 1).to_le_bytes();
    let h = (height - 1).to_le_bytes();
    bytes.extend_from_slice(&w[..3]);
    bytes.extend_from_slice(&h[..3]);
    bytes
}

fn upload_body(bytes: &[u8]) -> Value {
    json!({ "dataBase64": STANDARD.encode(bytes) })
}

struct Member {
    token: String,
    user_id: UserId,
}

struct Fixture {
    pool: DbPool,
    app: Router,
    tenant: TenantId,
    other_tenant: TenantId,
    owner: Member,
    viewer: Member,
    editor: Member,
    plain: Member,
    ungranted: Member,
    outsider: Member,
    storage_dir: std::path::PathBuf,
}

impl Fixture {
    async fn new(migrator_url: &str, app_url: &str) -> TestResult<Self> {
        let migrator = DbPool::connect(migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(app_url, 8).await?;

        let tenant = TenantId::new();
        let other_tenant = TenantId::new();
        for (id, name) in [(tenant, "Avatar Tenant"), (other_tenant, "Other Tenant")] {
            sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, $3)")
                .bind(id.as_uuid())
                .bind(format!("avatars-{id}"))
                .bind(name)
                .execute(migrator.raw_pool())
                .await?;
        }

        struct UserSpec {
            label: &'static str,
            role_slug: &'static str,
            slug: &'static str,
            permissions: &'static [&'static str],
            tenant_admin: bool,
        }

        async fn add_user(
            migrator: &DbPool,
            pool: &DbPool,
            tenant: TenantId,
            spec: &UserSpec,
        ) -> TestResult<Member> {
            let label = spec.label;
            let user = UserId::new();
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
                .bind(user.as_uuid())
                .bind(format!("{label}-{user}@example.test"))
                .bind(label)
                .execute(migrator.raw_pool())
                .await?;
            let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(user.as_uuid())
            .bind(spec.role_slug)
            .execute(tx.conn())
            .await?;
            let owned: Vec<String> = spec.permissions.iter().map(ToString::to_string).collect();
            let role = RbacStore::create_role(&mut tx, spec.slug, label, &owned).await?;
            RbacStore::assign_role(&mut tx, user, role, None).await?;
            if spec.tenant_admin {
                RbacStore::upsert_resource_grant(
                    &mut tx,
                    "tenant",
                    tenant.as_uuid(),
                    PrincipalKind::User,
                    user.as_uuid(),
                    AccessLevel::Admin,
                )
                .await?;
            }
            tx.commit().await?;
            Ok(Member {
                token: token(pool, tenant, user).await?,
                user_id: user,
            })
        }

        macro_rules! spec {
            ($label:expr, $role_slug:expr, $slug:expr, $permissions:expr, $tenant_admin:expr) => {
                UserSpec {
                    label: $label,
                    role_slug: $role_slug,
                    slug: $slug,
                    permissions: $permissions,
                    tenant_admin: $tenant_admin,
                }
            };
        }
        let owner = add_user(
            &migrator,
            &pool,
            tenant,
            &spec!("owner", "admin", "admin", &["*"], true),
        )
        .await?;
        let viewer = add_user(
            &migrator,
            &pool,
            tenant,
            &spec!("viewer", "member", "viewer", &["agent.view"], false),
        )
        .await?;
        let editor = add_user(
            &migrator,
            &pool,
            tenant,
            &spec!(
                "editor",
                "member",
                "editor",
                &["agent.view", "agent.edit"],
                false
            ),
        )
        .await?;
        let plain = add_user(
            &migrator,
            &pool,
            tenant,
            &spec!("plain", "member", "plain", &["agent.view"], false),
        )
        .await?;
        let ungranted = add_user(
            &migrator,
            &pool,
            tenant,
            &spec!("ungranted", "member", "ungranted", &["agent.view"], false),
        )
        .await?;
        let outsider = add_user(
            &migrator,
            &pool,
            other_tenant,
            &spec!("outsider", "admin", "admin", &["*"], true),
        )
        .await?;

        let storage_dir =
            std::env::temp_dir().join(format!("rantai-it-avatars-{}", Uuid::now_v7()));
        let (app, openapi) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            storage: ObjectStore::local(&storage_dir),
            ..AppState::default()
        });
        for path in [
            "/v1/me/avatar",
            "/v1/agents/{id}/avatar",
            "/v1/avatars/{avatarId}",
        ] {
            assert!(openapi.paths.paths.contains_key(path), "missing {path}");
        }

        Ok(Self {
            pool,
            app,
            tenant,
            other_tenant,
            owner,
            viewer,
            editor,
            plain,
            ungranted,
            outsider,
            storage_dir,
        })
    }

    /// Objects left in the store for this tenant, orphans included.
    fn stored_objects(&self) -> usize {
        let dir = self
            .storage_dir
            .join(format!("tenants/{}/avatars", self.tenant.as_uuid()));
        std::fs::read_dir(dir).map_or(0, Iterator::count)
    }

    async fn create_agent(&self, name: &str) -> TestResult<Value> {
        json_expect(
            &self.app,
            Method::POST,
            "/v1/agents",
            &self.owner.token,
            Some(json!({ "name": name })),
            StatusCode::OK,
        )
        .await
    }

    async fn grant_agent(&self, agent_id: Uuid, user: UserId, level: AccessLevel) -> TestResult {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        RbacStore::upsert_resource_grant(
            &mut tx,
            "agent",
            agent_id,
            PrincipalKind::User,
            user.as_uuid(),
            level,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn get_agent(&self, token: &str, agent_id: Uuid) -> TestResult<Value> {
        json_expect(
            &self.app,
            Method::GET,
            &format!("/v1/agents/{agent_id}"),
            token,
            None,
            StatusCode::OK,
        )
        .await
    }

    async fn avatar_count(&self, agent_id: Option<Uuid>, user_id: Option<Uuid>) -> TestResult<i64> {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM avatar_images WHERE tenant_id = $1 \
             AND (($2::uuid IS NOT NULL AND agent_id = $2) \
               OR ($3::uuid IS NOT NULL AND user_id = $3))",
        )
        .bind(self.tenant.as_uuid())
        .bind(agent_id)
        .bind(user_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(count)
    }
}

async fn fixture() -> TestResult<Option<Fixture>> {
    match pg_urls() {
        Some((migrator, app)) => Ok(Some(Fixture::new(&migrator, &app).await?)),
        None => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
            );
            Ok(None)
        }
    }
}

fn avatar_url_of(profile: &Value) -> TestResult<Option<String>> {
    match profile.get("avatarUrl") {
        Some(Value::Null) => Ok(None),
        Some(Value::String(url)) => Ok(Some(url.clone())),
        other => Err(format!("avatarUrl missing or non-string: {other:?}").into()),
    }
}

async fn get_bytes(
    fx: &Fixture,
    token: &str,
    url: &str,
) -> TestResult<(StatusCode, Vec<u8>, axum::http::HeaderMap)> {
    let res = call(&fx.app, Method::GET, url, token, None).await?;
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await?.to_bytes().to_vec();
    Ok((status, bytes, headers))
}

async fn put_avatar(
    app: Router,
    token: &str,
    uri: &str,
    body: Value,
) -> Result<(StatusCode, String), String> {
    let req = axum::http::Request::builder()
        .method(Method::PUT)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .map_err(|err| err.to_string())?;
    let Ok(res) = app.oneshot(req).await;
    let status = res.status();
    let text = String::from_utf8(
        res.into_body()
            .collect()
            .await
            .map_err(|err| err.to_string())?
            .to_bytes()
            .to_vec(),
    )
    .map_err(|err| err.to_string())?;
    Ok((status, text))
}

#[tokio::test]
async fn me_avatar_upload_read_replace_delete() -> TestResult {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };

    let me = json_expect(
        &fx.app,
        Method::GET,
        "/v1/me",
        &fx.owner.token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(avatar_url_of(&me)?, None);

    let png = png(8, 8, TINY_PNG.len());
    let profile = json_expect(
        &fx.app,
        Method::PUT,
        "/v1/me/avatar",
        &fx.owner.token,
        Some(upload_body(&png)),
        StatusCode::OK,
    )
    .await?;
    let url = avatar_url_of(&profile)?.ok_or("avatarUrl must be set after upload")?;
    assert!(url.starts_with("/v1/avatars/"), "{url}");

    // Any active member of the same tenant may read a user photo; another tenant may not.
    let (status, bytes, headers) = get_bytes(&fx, &fx.plain.token, &url).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, png);
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("image/png")
    );
    assert_eq!(
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("default-src 'none'; sandbox")
    );
    assert_eq!(
        headers
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok()),
        Some("inline")
    );
    assert_eq!(
        headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-cache")
    );

    // A cached copy is confirmed only for a caller who may still read it.
    let etag = headers
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .ok_or("missing etag")?;
    for (token, expected) in [
        (&fx.plain.token, StatusCode::NOT_MODIFIED),
        (&fx.outsider.token, StatusCode::NOT_FOUND),
    ] {
        let req = axum::http::Request::builder()
            .uri(&url)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::IF_NONE_MATCH, etag)
            .body(axum::body::Body::empty())?;
        assert_eq!(fx.app.clone().oneshot(req).await?.status(), expected);
    }
    let (status, _, _) = get_bytes(&fx, &fx.outsider.token, &url).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Replacing mints a new id: the old URL is gone, the new one serves the new bytes.
    let jpg = jpeg(4, 6);
    let profile = json_expect(
        &fx.app,
        Method::PUT,
        "/v1/me/avatar",
        &fx.owner.token,
        Some(upload_body(&jpg)),
        StatusCode::OK,
    )
    .await?;
    let url2 = avatar_url_of(&profile)?.ok_or("avatarUrl must stay set after replace")?;
    assert_ne!(url2, url);
    let (status, _, _) = get_bytes(&fx, &fx.plain.token, &url).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, bytes, headers) = get_bytes(&fx, &fx.plain.token, &url2).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, jpg);
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("image/jpeg")
    );

    // Delete is idempotent and clears the URL on the profile.
    for _ in 0..2 {
        let profile = json_expect(
            &fx.app,
            Method::DELETE,
            "/v1/me/avatar",
            &fx.owner.token,
            None,
            StatusCode::OK,
        )
        .await?;
        assert_eq!(avatar_url_of(&profile)?, None);
    }
    let (status, _, _) = get_bytes(&fx, &fx.plain.token, &url2).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        fx.avatar_count(None, Some(fx.owner.user_id.as_uuid()))
            .await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn me_avatar_validation_rejects_bad_images() -> TestResult {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };

    let cases: Vec<(String, Value)> = vec![
        (
            "svg".into(),
            upload_body(b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"),
        ),
        (
            "gif".into(),
            upload_body(b"GIF89a\x01\x00\x01\x00\x00\x00\x00"),
        ),
        (
            "html".into(),
            upload_body(b"<!doctype html><html><body>x</body></html>"),
        ),
        (
            "truncated".into(),
            upload_body(TINY_PNG.get(..20).ok_or("short png")?),
        ),
        ("zero-width".into(), upload_body(&png(0, 1, TINY_PNG.len()))),
        (
            "zero-height".into(),
            upload_body(&png(1, 0, TINY_PNG.len())),
        ),
        (
            "too-wide".into(),
            upload_body(&png(1025, 1, TINY_PNG.len())),
        ),
        (
            "too-tall".into(),
            upload_body(&png(1, 1025, TINY_PNG.len())),
        ),
        ("oversize".into(), upload_body(&png(1, 1, 512 * 1024 + 1))),
        (
            "not-base64".into(),
            json!({ "dataBase64": "!!! not base64 !!!" }),
        ),
        ("empty".into(), json!({ "dataBase64": "" })),
    ];
    for (label, body) in cases {
        let res = call(
            &fx.app,
            Method::PUT,
            "/v1/me/avatar",
            &fx.owner.token,
            Some(body),
        )
        .await?;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{label}");
        let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
        let value: Value = serde_json::from_str(&text)?;
        assert_eq!(
            value.pointer("/error/errors/0/field"),
            Some(&json!("/dataBase64")),
            "{label}: {text}"
        );
    }

    // Nothing landed, and the type comes from magic bytes alone: a WebP with no declared
    // filename or MIME anywhere in the contract is accepted as image/webp.
    let me = json_expect(
        &fx.app,
        Method::GET,
        "/v1/me",
        &fx.owner.token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(avatar_url_of(&me)?, None);
    let profile = json_expect(
        &fx.app,
        Method::PUT,
        "/v1/me/avatar",
        &fx.owner.token,
        Some(upload_body(&webp(3, 2))),
        StatusCode::OK,
    )
    .await?;
    let url = avatar_url_of(&profile)?.ok_or("webp avatar must be set")?;
    let (status, bytes, headers) = get_bytes(&fx, &fx.owner.token, &url).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, webp(3, 2));
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("image/webp")
    );
    Ok(())
}

#[tokio::test]
async fn agent_avatar_access_draft_state_and_delete() -> TestResult {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };

    let agent = fx.create_agent("Avatar Agent").await?;
    let agent_id = id(&agent)?;
    assert_eq!(avatar_url_of(&agent)?, None);
    let baseline_draft = agent.get("draftRevision").cloned();
    let baseline_version = agent.get("version").cloned();
    let baseline_unpublished = agent.get("hasUnpublishedChanges").cloned();

    fx.grant_agent(agent_id, fx.viewer.user_id, AccessLevel::View)
        .await?;

    // Positive control pair: the view-only member is denied (404) beside the owner's 200.
    let png = png(5, 5, TINY_PNG.len());
    let res = call(
        &fx.app,
        Method::PUT,
        &format!("/v1/agents/{agent_id}/avatar"),
        &fx.viewer.token,
        Some(upload_body(&png)),
    )
    .await?;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(fx.stored_objects(), 0, "a denied upload must store nothing");

    let updated = json_expect(
        &fx.app,
        Method::PUT,
        &format!("/v1/agents/{agent_id}/avatar"),
        &fx.owner.token,
        Some(upload_body(&png)),
        StatusCode::OK,
    )
    .await?;
    let url = avatar_url_of(&updated)?.ok_or("agent avatarUrl must be set")?;
    // The photo applies at once and is not part of the draft.
    assert_eq!(updated.get("draftRevision"), baseline_draft.as_ref());
    assert_eq!(updated.get("version"), baseline_version.as_ref());
    assert_eq!(
        updated.get("hasUnpublishedChanges"),
        baseline_unpublished.as_ref()
    );

    // Granted viewer reads it (and sees the URL on the agent); ungranted member and
    // other-tenant user both get 404.
    let seen = fx.get_agent(&fx.viewer.token, agent_id).await?;
    assert_eq!(avatar_url_of(&seen)?, Some(url.clone()));
    let (status, bytes, _) = get_bytes(&fx, &fx.viewer.token, &url).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, png);
    for denied in [&fx.ungranted.token, &fx.outsider.token] {
        let (status, _, _) = get_bytes(&fx, denied, &url).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // The list carries the URL too (filled without a per-agent query).
    let list = json_expect(
        &fx.app,
        Method::GET,
        "/v1/agents",
        &fx.owner.token,
        None,
        StatusCode::OK,
    )
    .await?;
    let listed = list
        .pointer("/data")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|row| row.get("id") == Some(&json!(agent_id)))
        })
        .ok_or("agent missing from list")?;
    assert_eq!(avatar_url_of(listed)?, Some(url.clone()));

    // Replace: old URL 404s for the granted viewer, new URL serves.
    let jpg = jpeg(2, 2);
    let updated = json_expect(
        &fx.app,
        Method::PUT,
        &format!("/v1/agents/{agent_id}/avatar"),
        &fx.owner.token,
        Some(upload_body(&jpg)),
        StatusCode::OK,
    )
    .await?;
    let url2 = avatar_url_of(&updated)?.ok_or("replaced avatarUrl must be set")?;
    assert_ne!(url2, url);
    let (status, _, _) = get_bytes(&fx, &fx.viewer.token, &url).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = get_bytes(&fx, &fx.viewer.token, &url2).await?;
    assert_eq!(status, StatusCode::OK);

    // Delete: viewer still denied; owner delete is idempotent with a null URL.
    let res = call(
        &fx.app,
        Method::DELETE,
        &format!("/v1/agents/{agent_id}/avatar"),
        &fx.viewer.token,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    for _ in 0..2 {
        let updated = json_expect(
            &fx.app,
            Method::DELETE,
            &format!("/v1/agents/{agent_id}/avatar"),
            &fx.owner.token,
            None,
            StatusCode::OK,
        )
        .await?;
        assert_eq!(avatar_url_of(&updated)?, None);
    }
    assert_eq!(fx.avatar_count(Some(agent_id), None).await?, 0);
    assert_eq!(
        fx.stored_objects(),
        0,
        "replace and delete must leave no objects"
    );

    // A deleted agent's photo is unreadable and cannot be replaced.
    let updated = json_expect(
        &fx.app,
        Method::PUT,
        &format!("/v1/agents/{agent_id}/avatar"),
        &fx.owner.token,
        Some(upload_body(&png)),
        StatusCode::OK,
    )
    .await?;
    let url3 = avatar_url_of(&updated)?.ok_or("avatarUrl must be set before agent delete")?;
    let res = call(
        &fx.app,
        Method::DELETE,
        &format!("/v1/agents/{agent_id}"),
        &fx.owner.token,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let (status, _, _) = get_bytes(&fx, &fx.owner.token, &url3).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let res = call(
        &fx.app,
        Method::PUT,
        &format!("/v1/agents/{agent_id}/avatar"),
        &fx.owner.token,
        Some(upload_body(&png)),
    )
    .await?;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn agent_avatar_member_feature_gate_blocks_non_admin_editor() -> TestResult {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };

    let agent = fx.create_agent("Gated Agent").await?;
    let agent_id = id(&agent)?;
    fx.grant_agent(agent_id, fx.editor.user_id, AccessLevel::Edit)
        .await?;

    // With the Agents member page disabled, a non-admin editor is refused (403) by the
    // feature gate — checked before edit authorization, exactly as in `update_agent`.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "INSERT INTO tenant_feature_policies (tenant_id, allow_member_agents_page) \
             VALUES ($1, false) \
             ON CONFLICT (tenant_id) DO UPDATE SET allow_member_agents_page = false",
        )
        .bind(fx.tenant.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let res = call(
        &fx.app,
        Method::PUT,
        &format!("/v1/agents/{agent_id}/avatar"),
        &fx.editor.token,
        Some(upload_body(&png(1, 1, TINY_PNG.len()))),
    )
    .await?;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Positive control: the tenant admin bypasses the member gate.
    let updated = json_expect(
        &fx.app,
        Method::PUT,
        &format!("/v1/agents/{agent_id}/avatar"),
        &fx.owner.token,
        Some(upload_body(&png(1, 1, TINY_PNG.len()))),
        StatusCode::OK,
    )
    .await?;
    assert!(avatar_url_of(&updated)?.is_some());
    Ok(())
}

#[tokio::test]
async fn concurrent_avatar_puts_leave_exactly_one_row() -> TestResult {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };

    let agent = fx.create_agent("Race Agent").await?;
    let agent_id = id(&agent)?;
    fx.grant_agent(agent_id, fx.viewer.user_id, AccessLevel::View)
        .await?;

    // Six simultaneous uploads for one agent: the row lock serializes them, so exactly
    // one row survives and exactly one returned URL still serves.
    let mut handles = Vec::new();
    for pad in 0..6usize {
        let app = fx.app.clone();
        let token = fx.owner.token.clone();
        let body = upload_body(&png(9, 9, TINY_PNG.len() + pad));
        let uri = format!("/v1/agents/{agent_id}/avatar");
        handles.push(tokio::spawn(async move {
            put_avatar(app, &token, &uri, body).await
        }));
    }
    let mut urls = Vec::new();
    for handle in handles {
        let (status, text) = handle.await??;
        assert_eq!(status, StatusCode::OK, "{text}");
        let value: Value = serde_json::from_str(&text)?;
        urls.push(avatar_url_of(&value)?.ok_or("missing avatarUrl")?);
    }
    assert_eq!(fx.avatar_count(Some(agent_id), None).await?, 1);
    let mut serving = 0;
    for url in &urls {
        let (status, _, _) = get_bytes(&fx, &fx.viewer.token, url).await?;
        if status == StatusCode::OK {
            serving += 1;
        } else {
            assert_eq!(status, StatusCode::NOT_FOUND);
        }
    }
    assert_eq!(serving, 1, "exactly one surviving URL must serve: {urls:?}");

    // Same race on the caller's own photo (membership row lock).
    let mut handles = Vec::new();
    for pad in 0..4usize {
        let app = fx.app.clone();
        let token = fx.owner.token.clone();
        let body = upload_body(&png(7, 7, TINY_PNG.len() + pad));
        handles.push(tokio::spawn(async move {
            put_avatar(app, &token, "/v1/me/avatar", body).await
        }));
    }
    let mut urls = Vec::new();
    for handle in handles {
        let (status, text) = handle.await??;
        assert_eq!(status, StatusCode::OK, "{text}");
        let value: Value = serde_json::from_str(&text)?;
        urls.push(avatar_url_of(&value)?.ok_or("missing avatarUrl")?);
    }
    assert_eq!(
        fx.avatar_count(None, Some(fx.owner.user_id.as_uuid()))
            .await?,
        1
    );
    let mut serving = 0;
    for url in &urls {
        let (status, _, _) = get_bytes(&fx, &fx.plain.token, url).await?;
        if status == StatusCode::OK {
            serving += 1;
        }
    }
    assert_eq!(serving, 1, "exactly one surviving URL must serve: {urls:?}");
    assert_eq!(fx.stored_objects(), 2, "one object per subject, no orphans");
    Ok(())
}

#[tokio::test]
async fn rls_other_tenant_context_sees_no_avatar_rows() -> TestResult {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };

    json_expect(
        &fx.app,
        Method::PUT,
        "/v1/me/avatar",
        &fx.owner.token,
        Some(upload_body(&png(2, 2, TINY_PNG.len()))),
        StatusCode::OK,
    )
    .await?;
    let agent = fx.create_agent("RLS Agent").await?;
    let agent_id = id(&agent)?;
    json_expect(
        &fx.app,
        Method::PUT,
        &format!("/v1/agents/{agent_id}/avatar"),
        &fx.owner.token,
        Some(upload_body(&png(2, 2, TINY_PNG.len()))),
        StatusCode::OK,
    )
    .await?;

    // A direct query under the other tenant's context (no tenant filter in SQL) sees
    // nothing: forced RLS, not the application's WHERE clause, keeps tenants apart.
    let mut tx = fx
        .pool
        .begin_tenant(fx.other_tenant, Some(fx.outsider.user_id))
        .await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM avatar_images")
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    assert_eq!(count, 0);

    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM avatar_images")
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    assert_eq!(count, 2);
    Ok(())
}

/// Waits until some other backend is blocked by `pid`, so a race test knows the request got past
/// authentication and is waiting on the lock the test holds.
async fn wait_until_blocking(pool: &DbPool, pid: i32) -> TestResult {
    for _ in 0..200 {
        let blocked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(pid)
        .fetch_one(pool.raw_pool())
        .await?;
        if blocked {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    Err("the request never waited on the held lock".into())
}

async fn send(
    app: Router,
    method: Method,
    token: String,
    uri: String,
    body: Option<Value>,
) -> Result<StatusCode, String> {
    call(&app, method, &uri, &token, body)
        .await
        .map(|res| res.status())
        .map_err(|err| err.to_string())
}

#[tokio::test]
async fn offboarding_during_a_photo_write_refuses_it() -> TestResult {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let agent = fx.create_agent("Offboard Race Agent").await?;
    let agent_id = id(&agent)?;
    fx.grant_agent(agent_id, fx.editor.user_id, AccessLevel::Edit)
        .await?;
    let photo = upload_body(&png(3, 3, TINY_PNG.len()));
    let targets = [
        "/v1/me/avatar".to_owned(),
        format!("/v1/agents/{agent_id}/avatar"),
    ];

    // Positive control: the same member may write both photos before being offboarded.
    for uri in &targets {
        let status = send(
            fx.app.clone(),
            Method::PUT,
            fx.editor.token.clone(),
            uri.clone(),
            Some(photo.clone()),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{uri}");
    }
    assert_eq!(fx.stored_objects(), 2);

    for method in [Method::PUT, Method::DELETE] {
        for uri in &targets {
            let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(tx.conn())
                .await?;
            set_membership_status(&mut tx, fx.editor.user_id, "offboarded").await?;
            let body = (method == Method::PUT).then(|| photo.clone());
            let request = tokio::spawn(send(
                fx.app.clone(),
                method.clone(),
                fx.editor.token.clone(),
                uri.clone(),
                body,
            ));
            wait_until_blocking(&fx.pool, pid).await?;
            tx.commit().await?;
            assert_eq!(request.await??, StatusCode::NOT_FOUND, "{method} {uri}");

            let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
            set_membership_status(&mut tx, fx.editor.user_id, "active").await?;
            tx.commit().await?;
        }
    }
    assert_eq!(fx.avatar_count(Some(agent_id), None).await?, 1);
    assert_eq!(
        fx.avatar_count(None, Some(fx.editor.user_id.as_uuid()))
            .await?,
        1
    );
    assert_eq!(fx.stored_objects(), 2, "refused uploads must leave nothing");
    Ok(())
}

async fn set_membership_status(
    tx: &mut agents_db::TenantTx<'_>,
    user: UserId,
    status: &str,
) -> TestResult {
    sqlx::query("UPDATE tenant_memberships SET status = $1 WHERE user_id = $2")
        .bind(status)
        .bind(user.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

#[tokio::test]
async fn grant_revoked_while_waiting_for_the_agent_lock_refuses_the_write() -> TestResult {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let agent = fx.create_agent("Grant Race Agent").await?;
    let agent_id = id(&agent)?;
    fx.grant_agent(agent_id, fx.editor.user_id, AccessLevel::Edit)
        .await?;
    let uri = format!("/v1/agents/{agent_id}/avatar");
    let status = send(
        fx.app.clone(),
        Method::PUT,
        fx.editor.token.clone(),
        uri.clone(),
        Some(upload_body(&png(3, 3, TINY_PNG.len()))),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);

    let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(tx.conn())
        .await?;
    sqlx::query("SELECT 1 FROM agents WHERE id = $1 FOR UPDATE")
        .bind(agent_id)
        .execute(tx.conn())
        .await?;
    let request = tokio::spawn(send(
        fx.app.clone(),
        Method::DELETE,
        fx.editor.token.clone(),
        uri,
        None,
    ));
    wait_until_blocking(&fx.pool, pid).await?;
    sqlx::query("DELETE FROM resource_grants WHERE resource_id = $1 AND principal_id = $2")
        .bind(agent_id)
        .bind(fx.editor.user_id.as_uuid())
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    assert_eq!(request.await??, StatusCode::NOT_FOUND);
    assert_eq!(fx.avatar_count(Some(agent_id), None).await?, 1);
    Ok(())
}

#[tokio::test]
async fn edit_without_view_gets_no_agent_back() -> TestResult {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let agent = fx.create_agent("Hidden Agent").await?;
    let agent_id = id(&agent)?;
    fx.grant_agent(agent_id, fx.editor.user_id, AccessLevel::Edit)
        .await?;
    let uri = format!("/v1/agents/{agent_id}/avatar");
    let remove = |uri: String| {
        send(
            fx.app.clone(),
            Method::DELETE,
            fx.editor.token.clone(),
            uri,
            None,
        )
    };
    assert_eq!(remove(uri.clone()).await?, StatusCode::OK);

    // "view" passes the edit check's own view gate, but `GET /v1/agents/{id}` wants "agent.view".
    let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
    sqlx::query("UPDATE org_roles SET permissions = $1 WHERE slug = 'editor'")
        .bind(vec!["view".to_owned(), "agent.edit".to_owned()])
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    let get = send(
        fx.app.clone(),
        Method::GET,
        fx.editor.token.clone(),
        format!("/v1/agents/{agent_id}"),
        None,
    )
    .await?;
    assert_eq!(get, StatusCode::NOT_FOUND);
    assert_eq!(remove(uri).await?, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn database_refuses_foreign_tenants_and_foreign_objects() -> TestResult {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let tenant = fx.tenant.as_uuid();
    let own = |id: Uuid| format!("tenants/{tenant}/avatars/{id}");
    let other_key = format!("tenants/{}/files/secret", fx.other_tenant.as_uuid());
    let first = Uuid::now_v7();
    for (context, id, key, refusal) in [
        (
            fx.other_tenant,
            first,
            own(first),
            Some("row-level security"),
        ),
        (
            fx.tenant,
            first,
            other_key,
            Some("ck_avatar_images_own_object"),
        ),
        (fx.tenant, first, own(first), None),
    ] {
        let mut tx = fx.pool.begin_tenant(context, None).await?;
        let result = sqlx::query(
            "INSERT INTO avatar_images (id, tenant_id, user_id, mime_type, byte_size, object_key) \
             VALUES ($1, $2, $3, 'image/png', 1, $4)",
        )
        .bind(id)
        .bind(tenant)
        .bind(fx.owner.user_id.as_uuid())
        .bind(key)
        .execute(tx.conn())
        .await;
        match (refusal, result) {
            (None, result) => {
                result?;
            }
            (Some(reason), Err(err)) => assert!(err.to_string().contains(reason), "{err}"),
            (Some(reason), Ok(_)) => return Err(format!("accepted, wanted {reason}").into()),
        }
    }
    Ok(())
}

#[tokio::test]
async fn oversized_request_body_is_refused_before_decoding() -> TestResult {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let status = send(
        fx.app.clone(),
        Method::PUT,
        fx.owner.token.clone(),
        "/v1/me/avatar".to_owned(),
        Some(json!({ "dataBase64": "A".repeat(800 * 1024) })),
    )
    .await?;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    Ok(())
}

#[tokio::test]
async fn agents_page_turned_off_while_waiting_for_the_lock_refuses_the_write() -> TestResult {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let agent = fx.create_agent("Policy Race Agent").await?;
    let agent_id = id(&agent)?;
    fx.grant_agent(agent_id, fx.editor.user_id, AccessLevel::Edit)
        .await?;
    let uri = format!("/v1/agents/{agent_id}/avatar");
    let status = send(
        fx.app.clone(),
        Method::PUT,
        fx.editor.token.clone(),
        uri.clone(),
        Some(upload_body(&png(3, 3, TINY_PNG.len()))),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);

    let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(tx.conn())
        .await?;
    sqlx::query("SELECT 1 FROM agents WHERE id = $1 FOR UPDATE")
        .bind(agent_id)
        .execute(tx.conn())
        .await?;
    let request = tokio::spawn(send(
        fx.app.clone(),
        Method::DELETE,
        fx.editor.token.clone(),
        uri,
        None,
    ));
    wait_until_blocking(&fx.pool, pid).await?;
    sqlx::query(
        "INSERT INTO tenant_feature_policies (tenant_id, allow_member_agents_page) \
         VALUES ($1, false) \
         ON CONFLICT (tenant_id) DO UPDATE SET allow_member_agents_page = false",
    )
    .bind(fx.tenant.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(request.await??, StatusCode::FORBIDDEN);
    assert_eq!(fx.avatar_count(Some(agent_id), None).await?, 1);
    Ok(())
}

#[tokio::test]
async fn cached_agent_photo_is_refused_once_the_grant_is_gone() -> TestResult {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let agent = fx.create_agent("Cached Agent").await?;
    let agent_id = id(&agent)?;
    fx.grant_agent(agent_id, fx.viewer.user_id, AccessLevel::View)
        .await?;
    let updated = json_expect(
        &fx.app,
        Method::PUT,
        &format!("/v1/agents/{agent_id}/avatar"),
        &fx.owner.token,
        Some(upload_body(&png(3, 3, TINY_PNG.len()))),
        StatusCode::OK,
    )
    .await?;
    let url = avatar_url_of(&updated)?.ok_or("missing avatarUrl")?;
    let etag = format!("\"{}\"", url.trim_start_matches("/v1/avatars/"));
    let conditional = |tag: String| {
        axum::http::Request::builder()
            .uri(&url)
            .header(header::AUTHORIZATION, format!("Bearer {}", fx.viewer.token))
            .header(header::IF_NONE_MATCH, tag)
            .body(axum::body::Body::empty())
    };
    for (tag, expected) in [
        (etag.clone(), StatusCode::NOT_MODIFIED),
        ("*".to_owned(), StatusCode::NOT_MODIFIED),
        ("\"other\"".to_owned(), StatusCode::OK),
    ] {
        let res = fx.app.clone().oneshot(conditional(tag)?).await?;
        assert_eq!(res.status(), expected);
    }

    let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
    sqlx::query("DELETE FROM resource_grants WHERE resource_id = $1 AND principal_id = $2")
        .bind(agent_id)
        .bind(fx.viewer.user_id.as_uuid())
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    let res = fx.app.clone().oneshot(conditional(etag)?).await?;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    Ok(())
}
