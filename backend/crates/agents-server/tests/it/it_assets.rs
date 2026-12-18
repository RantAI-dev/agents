//! P0 shared asset service: registration, normalization jobs, inventory, promotion,
//! revocation, version pins and cleanup against real PostgreSQL on `rantai_app`.
#![allow(
    clippy::indexing_slicing,
    reason = "integration test reads fixed JSON fixture pointers"
)]
use crate::common::*;

use std::error::Error;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;

use agents_auth::sessions::Principal;
use agents_db::DbPool;
use agents_kernel::{SessionId, TenantId, UserId};
use agents_server::routes_assets::pins::{VersionPinRequest, resolve_and_pin_version_assets};
use agents_server::storage::ObjectStore;
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

pub(crate) type TestResult<T = ()> = Result<T, Box<dyn Error>>;
type TestFut<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

async fn join_all<'a, T>(mut futures: Vec<TestFut<'a, T>>) -> Vec<T> {
    let mut outputs: Vec<Option<T>> = (0..futures.len()).map(|_| None).collect();
    poll_fn(|cx| {
        let mut pending = false;
        for (index, future) in futures.iter_mut().enumerate() {
            if outputs.get(index).is_some_and(Option::is_some) {
                continue;
            }
            match future.as_mut().poll(cx) {
                Poll::Ready(value) => {
                    if let Some(slot) = outputs.get_mut(index) {
                        *slot = Some(value);
                    }
                }
                Poll::Pending => pending = true,
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(outputs.iter_mut().filter_map(Option::take).collect())
        }
    })
    .await
}

pub(crate) const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

const QUEUE_LOCK: i64 = 4_800_048;

pub(crate) struct Env {
    pub(crate) pool: DbPool,
    pub(crate) maint: DbPool,
    pub(crate) store: ObjectStore,
    pub(crate) app: Router,
    pub(crate) _lock: sqlx::Transaction<'static, sqlx::Postgres>,
    pub(crate) tenant: TenantId,
    pub(crate) outsider_tenant: TenantId,
    pub(crate) peer: UserId,
    pub(crate) owner: UserId,
    pub(crate) owner_token: String,
    pub(crate) peer_token: String,
    pub(crate) outsider_token: String,
    pub(crate) storage_dir: std::path::PathBuf,
}

pub(crate) async fn setup(label: &str) -> TestResult<Option<Env>> {
    let Some((migrator_url, app_url)) = require_pg() else {
        return Ok(None);
    };
    let Ok(maint_url) = std::env::var("MAINTENANCE_DATABASE_URL") else {
        assert!(
            std::env::var("CI").is_err(),
            "MAINTENANCE_DATABASE_URL must be set in CI"
        );
        return Ok(None);
    };
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let mut lock = migrator.raw_pool().begin().await?;
    sqlx::raw_sql("SET LOCAL lock_timeout = 0")
        .execute(&mut *lock)
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(QUEUE_LOCK)
        .execute(&mut *lock)
        .await?;
    let pool = DbPool::connect(&app_url, 8).await?;
    let maint = DbPool::connect(&maint_url, 4).await?;
    let tenant = new_tenant(&migrator, label).await?;
    let outsider_tenant = new_tenant(&migrator, &format!("{label}-b")).await?;
    let owner = new_user(&migrator, &format!("{label}-owner")).await?;
    let peer = new_user(&migrator, &format!("{label}-peer")).await?;
    let outsider = new_user(&migrator, &format!("{label}-outsider")).await?;
    add_membership(&pool, tenant, owner, "member").await?;
    add_membership(&pool, tenant, peer, "member").await?;
    add_membership(&pool, outsider_tenant, outsider, "member").await?;
    {
        let mut tx = pool.begin_tenant(tenant, None).await?;
        let owner_role = agents_db::rbac::RbacStore::create_role(
            &mut tx,
            "owner_tools",
            "Owner tools",
            &["*".to_owned()],
        )
        .await?;
        let peer_role = agents_db::rbac::RbacStore::create_role(
            &mut tx,
            "member_tools",
            "Member tools",
            &["prism.view".to_owned(), "project.view".to_owned()],
        )
        .await?;
        agents_db::rbac::RbacStore::assign_role(&mut tx, owner, owner_role, None).await?;
        agents_db::rbac::RbacStore::assign_role(&mut tx, peer, peer_role, None).await?;
        tx.commit().await?;
    }
    {
        let mut tx = pool.begin_tenant(outsider_tenant, None).await?;
        let role =
            agents_db::rbac::RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()])
                .await?;
        agents_db::rbac::RbacStore::assign_role(&mut tx, outsider, role, None).await?;
        tx.commit().await?;
    }
    let owner_token = token(&pool, tenant, owner).await?;
    let peer_token = token(&pool, tenant, peer).await?;
    let outsider_token = token(&pool, outsider_tenant, outsider).await?;
    let storage_dir = std::env::temp_dir().join(format!("rantai-it-assets-{}", Uuid::now_v7()));
    let store = ObjectStore::local(&storage_dir);
    agents_worker::files::register_store(&pool, &store).await?;
    let (app, _) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        storage: store.clone(),
        ..AppState::default()
    });
    Ok(Some(Env {
        pool,
        maint,
        store,
        app,
        _lock: lock,
        tenant,
        outsider_tenant,
        peer,
        owner,
        owner_token,
        peer_token,
        outsider_token,
        storage_dir,
    }))
}

pub(crate) async fn upload_png(app: &Router, token: &str, incognito: bool) -> TestResult<Uuid> {
    let res = call(
        app,
        Method::POST,
        "/v1/files",
        token,
        Some(json!({
            "filename": "logo.png",
            "dataBase64": STANDARD.encode(TINY_PNG),
            "isIncognito": incognito,
        })),
    )
    .await?;
    let status = res.status();
    let value: Value = body_json(res).await?;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    id(&value)
}

pub(crate) async fn post_message(
    app: &Router,
    token: &str,
    chat: Uuid,
    body: Value,
) -> TestResult<()> {
    let res = call(
        app,
        Method::POST,
        &format!("/v1/chats/{chat}/messages"),
        token,
        Some(body),
    )
    .await?;
    let status = res.status();
    let bytes = res.into_body().collect().await?.to_bytes();
    assert_eq!(
        status,
        StatusCode::OK,
        "message failed: {}",
        String::from_utf8_lossy(&bytes)
    );
    Ok(())
}

pub(crate) async fn drain_asset_jobs(env: &Env, tenant: TenantId) -> TestResult<()> {
    for _ in 0..20 {
        if !agents_worker::assets::run_next_asset_normalization_job(
            &env.maint,
            &env.store,
            Some(tenant),
        )
        .await?
        {
            break;
        }
    }
    Ok(())
}

async fn wait_for_asset(env: &Env, tenant: TenantId, source_id: Uuid) -> TestResult<Uuid> {
    let mut tx = env.pool.begin_tenant(tenant, Some(env.owner)).await?;
    let asset_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM assets \
         WHERE tenant_id = $1 AND source_kind = 'chat_attachment' AND source_id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(source_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    drain_asset_jobs(env, tenant).await?;
    let mut tx = env.pool.begin_tenant(tenant, Some(env.owner)).await?;
    let status: String = sqlx::query_scalar("SELECT status FROM assets WHERE id = $1")
        .bind(asset_id)
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    assert_eq!(
        status, "ready",
        "asset should be ready after worker normalization"
    );
    Ok(asset_id)
}

pub(crate) async fn asset_fixture(env: &Env, token: &str, chat: Uuid) -> TestResult<(Uuid, Uuid)> {
    let attachment = upload_png(&env.app, token, false).await?;
    post_message(
        &env.app,
        token,
        chat,
        json!({
            "content": "Look at this logo",
            "attachmentIds": [attachment],
        }),
    )
    .await?;
    let asset = wait_for_asset(env, env.tenant, attachment).await?;
    Ok((asset, attachment))
}

pub(crate) async fn seed_prism_version(
    tx: &mut agents_db::TenantTx<'_>,
    tenant: Uuid,
    owner: Uuid,
    prism_id: Uuid,
    version: i32,
) -> TestResult<()> {
    let now = chrono::Utc::now();
    sqlx::query(
        "INSERT INTO prisms (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
         VALUES ($1, $2, $3, 'html', 'Asset page', $4, $5, $5)",
    )
    .bind(prism_id)
    .bind(tenant)
    .bind(owner)
    .bind(version)
    .bind(now)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO prism_versions (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, created_at) \
         VALUES ($1, $2, $3, $4, 'k', 'h', '<html></html>', $5)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .bind(now)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO resource_grants \
           (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
         VALUES ($1, $2, 'prism', $3, 'user', $4, 'admin') \
         ON CONFLICT (tenant_id, resource_kind, resource_id, principal_kind, principal_id) \
         DO UPDATE SET access_level = EXCLUDED.access_level",
    )
    .bind(Uuid::now_v7())
    .bind(tenant)
    .bind(prism_id)
    .bind(owner)
    .execute(tx.conn())
    .await?;
    Ok(())
}

async fn insert_run(
    tx: &mut agents_db::TenantTx<'_>,
    tenant: Uuid,
    chat: Uuid,
    user: Uuid,
    run_id: Uuid,
) -> TestResult<()> {
    sqlx::query(
        "INSERT INTO chat_runs (id, tenant_id, session_id, user_id, status) \
         VALUES ($1, $2, $3, $4, 'completed')",
    )
    .bind(run_id)
    .bind(tenant)
    .bind(chat)
    .bind(user)
    .execute(tx.conn())
    .await?;
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "test helper mirrors every column of a turn asset row"
)]
async fn insert_turn_asset(
    tx: &mut agents_db::TenantTx<'_>,
    tenant: Uuid,
    chat: Uuid,
    run: Uuid,
    actor: Uuid,
    message_id: Option<Uuid>,
    handle: &str,
    asset_id: Uuid,
    use_kind: &str,
) -> TestResult<()> {
    let sha: String = sqlx::query_scalar(
        "SELECT COALESCE((SELECT sha256 FROM asset_renditions \
                          WHERE tenant_id = $1 AND asset_id = $2 AND variant = 'canonical' LIMIT 1), \
                         '0000000000000000000000000000000000000000000000000000000000000000')",
    )
    .bind(tenant)
    .bind(asset_id)
    .fetch_one(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO turn_assets \
           (id, tenant_id, chat_id, run_id, actor_user_id, message_id, handle, asset_id, \
            asset_sha256, asset_revision, allowed_use, audience) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 1, $10, 'chat') \
         ON CONFLICT (tenant_id, run_id, handle) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tenant)
    .bind(chat)
    .bind(run)
    .bind(actor)
    .bind(message_id)
    .bind(handle)
    .bind(asset_id)
    .bind(&sha)
    .bind(use_kind)
    .execute(tx.conn())
    .await?;
    Ok(())
}

pub(crate) fn principal(tenant: TenantId, user: UserId) -> Principal {
    Principal {
        tenant_id: tenant,
        user_id: user,
        session_id: SessionId::new(),
        transport: agents_auth::AuthTransport::Background,
    }
}

#[tokio::test]
async fn assets_register_inventory_promote_revoke_and_cleanup() -> TestResult {
    let Some(env) = setup("assets-core").await? else {
        return Ok(());
    };
    let app = &env.app;
    let (_, openapi) = build_router_and_openapi(AppState::default());
    for path in [
        "/v1/chats/{id}/assets",
        "/v1/projects/{id}/assets",
        "/v1/asset-catalog",
        "/v1/assets/{id}",
        "/v1/assets/{id}/thumbnail",
        "/v1/assets/{id}/revoke",
        "/v1/assets/{id}/usage",
        "/v1/projects/{id}/assets/{assetId}",
        "/v1/prisms/{id}/versions/{version}/assets",
    ] {
        assert!(openapi.paths.paths.contains_key(path), "missing {path}");
    }

    let project: Value = json_expect(
        app,
        Method::POST,
        "/v1/projects",
        &env.owner_token,
        Some(json!({"name": "Launch"})),
        StatusCode::CREATED,
    )
    .await?;
    let project_id = id(&project)?;
    let chat: Value = json_expect(
        app,
        Method::POST,
        "/v1/chats",
        &env.owner_token,
        Some(json!({"title": "Saved chat", "projectId": project_id})),
        StatusCode::CREATED,
    )
    .await?;
    let chat_id = id(&chat)?;
    let incognito: Value = json_expect(
        app,
        Method::POST,
        "/v1/chats",
        &env.owner_token,
        Some(json!({"title": "Incognito", "isIncognito": true})),
        StatusCode::CREATED,
    )
    .await?;
    let incognito_id = id(&incognito)?;

    // Registration + worker normalization (pending -> ready).
    let attachment = upload_png(app, &env.owner_token, false).await?;
    post_message(
        app,
        &env.owner_token,
        chat_id,
        json!({"content": "Use this logo", "attachmentIds": [attachment]}),
    )
    .await?;
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let pending: (String, Option<String>) = sqlx::query_as(
        "SELECT status, failure_code FROM assets \
         WHERE tenant_id = $1 AND source_kind = 'chat_attachment' AND source_id = $2",
    )
    .bind(env.tenant.as_uuid())
    .bind(attachment)
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(pending.0, "pending");
    assert!(pending.1.is_none());
    let bindings: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM asset_bindings b JOIN assets a \
           ON a.tenant_id = b.tenant_id AND a.id = b.asset_id \
         WHERE a.source_kind = 'chat_attachment' AND a.source_id = $1 \
           AND b.scope_kind = 'chat_message' AND b.chat_id = $2",
    )
    .bind(attachment)
    .bind(chat_id)
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(bindings, 1);
    tx.commit().await?;
    let asset_id = wait_for_asset(&env, env.tenant, attachment).await?;
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let rendition_rows: Vec<(String, i32, i32, String)> = sqlx::query_as(
        "SELECT variant, width, height, sha256 FROM asset_renditions \
         WHERE tenant_id = $1 AND asset_id = $2 ORDER BY variant",
    )
    .bind(env.tenant.as_uuid())
    .bind(asset_id)
    .fetch_all(tx.conn())
    .await?;
    assert_eq!(rendition_rows.len(), 2);
    assert_eq!(
        rendition_rows.first().map(|row| row.0.as_str()),
        Some("canonical")
    );
    assert_eq!(
        rendition_rows.last().map(|row| row.0.as_str()),
        Some("thumbnail")
    );
    assert_eq!(
        rendition_rows.first().map(|row| (row.1, row.2)),
        Some((1, 1))
    );
    tx.commit().await?;

    // Inventory: owner sees ready asset, peer and cross-tenant see 404, no storage key leaks.
    let res = call(
        app,
        Method::GET,
        &format!("/v1/chats/{chat_id}/assets"),
        &env.owner_token,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let raw = res.into_body().collect().await?.to_bytes();
    let text = String::from_utf8(raw.to_vec())?;
    assert!(
        !text.contains("objectKey") && !text.contains("tenants/"),
        "{text}"
    );
    let page: Value = serde_json::from_str(&text)?;
    assert_eq!(page["data"].as_array().map(Vec::len), Some(1));
    assert_eq!(page["data"][0]["id"], json!(asset_id));
    assert_eq!(page["data"][0]["status"], json!("ready"));
    assert_eq!(page["data"][0]["width"], json!(1));
    assert_eq!(page["data"][0]["allowedUse"], json!("place"));
    for denied in [&env.peer_token, &env.outsider_token] {
        let res = call(
            app,
            Method::GET,
            &format!("/v1/chats/{chat_id}/assets"),
            denied,
            None,
        )
        .await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    // Detail + thumbnail repeat authorization on every call.
    let detail = json_expect(
        app,
        Method::GET,
        &format!("/v1/assets/{asset_id}"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(detail["label"], json!("logo"));
    let thumb = call(
        app,
        Method::GET,
        &format!("/v1/assets/{asset_id}/thumbnail"),
        &env.owner_token,
        None,
    )
    .await?;
    assert_eq!(thumb.status(), StatusCode::OK);
    let thumb_bytes = thumb.into_body().collect().await?.to_bytes();
    assert!(thumb_bytes.starts_with(b"\x89PNG"));
    for denied in [&env.outsider_token, &env.peer_token] {
        let res = call(
            app,
            Method::GET,
            &format!("/v1/assets/{asset_id}"),
            denied,
            None,
        )
        .await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        let res = call(
            app,
            Method::GET,
            &format!("/v1/assets/{asset_id}/thumbnail"),
            denied,
            None,
        )
        .await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    // Label/role edit.
    let patched = json_expect(
        app,
        Method::PATCH,
        &format!("/v1/assets/{asset_id}"),
        &env.owner_token,
        Some(json!({"label": "Parapedia logo", "role": "logo"})),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(patched["label"], json!("Parapedia logo"));
    assert_eq!(patched["role"], json!("logo"));
    let bad_role = call(
        app,
        Method::PATCH,
        &format!("/v1/assets/{asset_id}"),
        &env.owner_token,
        Some(json!({"role": "not_a_role"})),
    )
    .await?;
    assert_eq!(bad_role.status(), StatusCode::BAD_REQUEST);
    let peer_patch = call(
        app,
        Method::PATCH,
        &format!("/v1/assets/{asset_id}"),
        &env.peer_token,
        Some(json!({"label": "Nope"})),
    )
    .await?;
    assert_eq!(peer_patch.status(), StatusCode::NOT_FOUND);

    // Incognito never registers a durable asset, even when the upload itself was ordinary.
    let incog_attachment = upload_png(app, &env.owner_token, false).await?;
    post_message(
        app,
        &env.owner_token,
        incognito_id,
        json!({"content": "Private picture", "attachmentIds": [incog_attachment]}),
    )
    .await?;
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let incog_assets: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM assets \
         WHERE tenant_id = $1 AND source_kind = 'chat_attachment' AND source_id = $2",
    )
    .bind(env.tenant.as_uuid())
    .bind(incog_attachment)
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(
        incog_assets, 0,
        "incognito attachment must not register an asset"
    );
    tx.commit().await?;
    let incog_list = call(
        app,
        Method::GET,
        &format!("/v1/chats/{incognito_id}/assets"),
        &env.owner_token,
        None,
    )
    .await?;
    assert_eq!(incog_list.status(), StatusCode::NOT_FOUND);

    // Explicit reference-only selection persists on the chat binding.
    post_message(
        app,
        &env.owner_token,
        chat_id,
        json!({
            "content": "Reference only",
            "assetSelections": [{"assetId": asset_id, "use": "reference_only"}],
        }),
    )
    .await?;
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let uses: Vec<String> = sqlx::query_scalar(
        "SELECT allowed_use FROM asset_bindings \
         WHERE tenant_id = $1 AND asset_id = $2 AND scope_kind = 'chat_message' \
           AND revoked_at IS NULL",
    )
    .bind(env.tenant.as_uuid())
    .bind(asset_id)
    .fetch_all(tx.conn())
    .await?;
    assert!(
        uses.iter().all(|use_kind| use_kind == "reference_only"),
        "{uses:?}"
    );
    tx.commit().await?;
    let listed = json_expect(
        app,
        Method::GET,
        &format!("/v1/chats/{chat_id}/assets"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(listed["data"][0]["allowedUse"], json!("reference_only"));
    // Put it back to place for promotion below.
    post_message(
        app,
        &env.owner_token,
        chat_id,
        json!({
            "content": "Use it",
            "assetSelections": [{"assetId": asset_id, "use": "place"}],
        }),
    )
    .await?;

    // Catalog is data-only Lucide keys and searchable.
    let catalog = json_expect(
        app,
        Method::GET,
        "/v1/asset-catalog?q=knowledge%20search",
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert!(
        catalog["data"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["key"] == "icon:lucide/search"))
    );

    // Promotion: idempotency, audience confirmation, project permissions and races.
    let missing_key = call(
        app,
        Method::POST,
        &format!("/v1/projects/{project_id}/assets"),
        &env.owner_token,
        Some(json!({"assetId": asset_id})),
    )
    .await?;
    assert_eq!(missing_key.status(), StatusCode::BAD_REQUEST);
    let (missing_confirm_status, missing_confirm) = promote(
        app,
        &env.owner_token,
        project_id,
        "promo-confirm",
        json!({"assetId": asset_id}),
    )
    .await?;
    assert_eq!(missing_confirm_status, StatusCode::CONFLICT);
    assert_eq!(
        missing_confirm["error"]["code"],
        json!("approval_required"),
        "{missing_confirm}"
    );
    assert!(
        missing_confirm
            .pointer("/error/details/audience/fingerprint")
            .and_then(Value::as_str)
            .is_some(),
        "{missing_confirm}"
    );
    assert!(
        missing_confirm
            .pointer("/error/details/affectedArtifacts")
            .is_some()
    );
    let promo_token = confirm_token(&missing_confirm)?;
    let promoted = promote(
        app,
        &env.owner_token,
        project_id,
        "promo-1",
        json!({"assetId": asset_id, "confirmToken": promo_token}),
    )
    .await?;
    assert_eq!(promoted.0, StatusCode::CREATED, "{}", promoted.1);
    let promoted_id = promoted.1["id"].as_str().ok_or("missing promoted id")?;
    let promoted_uuid = Uuid::parse_str(promoted_id)?;
    assert_ne!(promoted_uuid, asset_id);
    assert_eq!(promoted.1["origin"], json!("project"));

    // Give peer project view so the positive control for viewing works, then view cannot edit.
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        agents_db::rbac::RbacStore::upsert_resource_grant(
            &mut tx,
            "project",
            project_id,
            agents_db::rbac::PrincipalKind::User,
            env.peer.as_uuid(),
            agents_db::rbac::AccessLevel::View,
        )
        .await?;
        tx.commit().await?;
    }
    let project_list = json_expect(
        app,
        Method::GET,
        &format!("/v1/projects/{project_id}/assets"),
        &env.peer_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert!(
        project_list["data"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == json!(promoted_uuid)))
    );
    let outsider_project = call(
        app,
        Method::GET,
        &format!("/v1/projects/{project_id}/assets"),
        &env.outsider_token,
        None,
    )
    .await?;
    assert_eq!(outsider_project.status(), StatusCode::NOT_FOUND);
    let peer_promote = promote(
        app,
        &env.peer_token,
        project_id,
        "promo-peer",
        json!({"assetId": asset_id}),
    )
    .await?;
    assert_eq!(peer_promote.0, StatusCode::FORBIDDEN);
    let outsider_promote = promote(
        app,
        &env.outsider_token,
        project_id,
        "promo-outsider",
        json!({"assetId": asset_id}),
    )
    .await?;
    assert_eq!(outsider_promote.0, StatusCode::NOT_FOUND);
    let peer_edit = call(
        app,
        Method::PATCH,
        &format!("/v1/assets/{promoted_uuid}"),
        &env.peer_token,
        Some(json!({"label": "No edit"})),
    )
    .await?;
    assert_eq!(peer_edit.status(), StatusCode::FORBIDDEN);
    let outsider_patch = call(
        app,
        Method::PATCH,
        &format!("/v1/assets/{promoted_uuid}"),
        &env.outsider_token,
        Some(json!({"label": "No edit"})),
    )
    .await?;
    assert_eq!(outsider_patch.status(), StatusCode::NOT_FOUND);
    let peer_remove = call(
        app,
        Method::DELETE,
        &format!("/v1/projects/{project_id}/assets/{promoted_uuid}"),
        &env.peer_token,
        None,
    )
    .await?;
    assert_eq!(peer_remove.status(), StatusCode::FORBIDDEN);
    let outsider_remove = call(
        app,
        Method::DELETE,
        &format!("/v1/projects/{project_id}/assets/{promoted_uuid}"),
        &env.outsider_token,
        None,
    )
    .await?;
    assert_eq!(outsider_remove.status(), StatusCode::NOT_FOUND);

    // Concurrent duplicate promotion with the same key converges on one copy.
    let key = "promo-race";
    let race_token = promotion_token(app, &env.owner_token, project_id, key, asset_id).await?;
    let body = json!({"assetId": asset_id, "confirmToken": race_token});
    let first = promote(app, &env.owner_token, project_id, key, body.clone());
    let second = promote(app, &env.owner_token, project_id, key, body);
    let results = join_all(vec![Box::pin(first), Box::pin(second)]).await;
    let mut ids = Vec::new();
    for result in results {
        let (status, value) = result?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        ids.push(id(&value)?);
    }
    assert_eq!(ids.len(), 2);
    assert_eq!(ids.first(), ids.last(), "same key must return one copy");
    let conflict = promote(
        app,
        &env.owner_token,
        project_id,
        key,
        json!({"assetId": promoted_uuid, "confirmToken": race_token}),
    )
    .await?;
    assert_eq!(
        conflict.0,
        StatusCode::CONFLICT,
        "changed payload must conflict"
    );

    let remove_challenge = call(
        app,
        Method::DELETE,
        &format!("/v1/projects/{project_id}/assets/{promoted_uuid}"),
        &env.owner_token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(remove_challenge.status(), StatusCode::CONFLICT);
    let remove_challenge_body: Value = body_json(remove_challenge).await?;
    assert_eq!(
        remove_challenge_body["error"]["code"],
        json!("approval_required"),
        "{remove_challenge_body}"
    );
    let remove_token = confirm_token(&remove_challenge_body)?;
    let removed = call(
        app,
        Method::DELETE,
        &format!("/v1/projects/{project_id}/assets/{promoted_uuid}"),
        &env.owner_token,
        Some(json!({"confirmToken": remove_token})),
    )
    .await?;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    let gone = call(
        app,
        Method::GET,
        &format!("/v1/assets/{promoted_uuid}"),
        &env.owner_token,
        None,
    )
    .await?;
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);

    // Global revocation requires confirmation and blocks delivery immediately.
    let unconfirmed = call(
        app,
        Method::POST,
        &format!("/v1/assets/{asset_id}/revoke"),
        &env.owner_token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(unconfirmed.status(), StatusCode::CONFLICT);
    let unconfirmed_body: Value = body_json(unconfirmed).await?;
    assert_eq!(
        unconfirmed_body["error"]["code"],
        json!("approval_required"),
        "{unconfirmed_body}"
    );
    assert!(
        unconfirmed_body
            .pointer("/error/details/audience/fingerprint")
            .and_then(Value::as_str)
            .is_some(),
        "{unconfirmed_body}"
    );
    assert!(
        unconfirmed_body
            .pointer("/error/details/affectedArtifacts")
            .is_some(),
        "{unconfirmed_body}"
    );
    let revoke_token = confirm_token(&unconfirmed_body)?;
    let peer_revoke = call(
        app,
        Method::POST,
        &format!("/v1/assets/{asset_id}/revoke"),
        &env.peer_token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(peer_revoke.status(), StatusCode::NOT_FOUND);
    let revoked = call(
        app,
        Method::POST,
        &format!("/v1/assets/{asset_id}/revoke"),
        &env.owner_token,
        Some(json!({"confirmToken": revoke_token})),
    )
    .await?;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    let gone_detail = call(
        app,
        Method::GET,
        &format!("/v1/assets/{asset_id}"),
        &env.owner_token,
        None,
    )
    .await?;
    assert_eq!(gone_detail.status(), StatusCode::NOT_FOUND);
    let gone_thumb = call(
        app,
        Method::GET,
        &format!("/v1/assets/{asset_id}/thumbnail"),
        &env.owner_token,
        None,
    )
    .await?;
    assert_eq!(gone_thumb.status(), StatusCode::NOT_FOUND);
    let usage = json_expect(
        app,
        Method::GET,
        &format!("/v1/assets/{asset_id}/usage"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(usage["status"], json!("revoked"));
    for denied in [&env.peer_token, &env.outsider_token] {
        let res = call(
            app,
            Method::GET,
            &format!("/v1/assets/{asset_id}/usage"),
            denied,
            None,
        )
        .await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }
    let unauth_catalog = call(app, Method::GET, "/v1/asset-catalog", "", None).await?;
    assert_eq!(unauth_catalog.status(), StatusCode::UNAUTHORIZED);

    // Orphan and revoked cleanup rows: a pinned asset survives, then deletes after pin release;
    // double sweeps are safe and the queued rendition objects are removed.
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        insert_run(
            &mut tx,
            env.tenant.as_uuid(),
            chat_id,
            env.owner.as_uuid(),
            Uuid::now_v7(),
        )
        .await?;
        let prism_id = Uuid::now_v7();
        seed_prism_version(
            &mut tx,
            env.tenant.as_uuid(),
            env.owner.as_uuid(),
            prism_id,
            1,
        )
        .await?;
        sqlx::query(
            "INSERT INTO prism_version_assets \
               (id, tenant_id, prism_id, version, handle, asset_id, rendition_id, digest, mime, \
                width, height, byte_size, allowed_use, authorizing_user_id) \
             SELECT $1, $2, $3, 1, 'asset:a1', a.id, r.id, r.sha256, r.mime, r.width, r.height, \
                    r.byte_size, 'place', $4 \
             FROM assets a JOIN asset_renditions r \
               ON r.tenant_id = a.tenant_id AND r.asset_id = a.id AND r.variant = 'canonical' \
             WHERE a.tenant_id = $2 AND a.id = $5",
        )
        .bind(Uuid::now_v7())
        .bind(env.tenant.as_uuid())
        .bind(prism_id)
        .bind(env.owner.as_uuid())
        .bind(asset_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let purged = agents_worker::files::purge_tenant_rows(&env.maint, env.tenant).await?;
    let _ = purged;
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let still_pinned: i64 = sqlx::query_scalar("SELECT count(*) FROM assets WHERE id = $1")
        .bind(asset_id)
        .fetch_one(tx.conn())
        .await?;
    assert_eq!(still_pinned, 1, "physical delete waits for pins");
    sqlx::query("DELETE FROM prism_versions WHERE tenant_id = $1 AND prism_id = $2")
        .bind(env.tenant.as_uuid())
        .bind(
            sqlx::query_scalar::<_, Uuid>(
                "SELECT prism_id FROM prism_version_assets WHERE tenant_id = $1 AND asset_id = $2 LIMIT 1",
            )
            .bind(env.tenant.as_uuid())
            .bind(asset_id)
            .fetch_one(tx.conn())
            .await?,
        )
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    let _ = agents_worker::files::purge_tenant_rows(&env.maint, env.tenant).await?;
    let second = agents_worker::files::purge_tenant_rows(&env.maint, env.tenant).await?;
    assert!(second <= 1000);
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM assets WHERE id = $1")
        .bind(asset_id)
        .fetch_one(tx.conn())
        .await?;
    let renditions_left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM asset_renditions WHERE asset_id = $1")
            .bind(asset_id)
            .fetch_one(tx.conn())
            .await?;
    tx.commit().await?;
    assert_eq!(left, 0, "unpinned revoked asset must be purged");
    assert_eq!(renditions_left, 0);

    agents_worker::files::register_store(&env.pool, &env.store).await?;
    let report = agents_worker::files::delete_objects(&env.maint, &env.store).await?;
    assert!(
        report.deleted >= 2,
        "queued rendition objects should be deleted"
    );
    let second_report = agents_worker::files::delete_objects(&env.maint, &env.store).await?;
    assert_eq!(second_report.deleted, 0, "double object sweep is safe");

    let _ = std::fs::remove_dir_all(&env.storage_dir);
    Ok(())
}

#[tokio::test]
async fn asset_lists_paginate_filter_and_bind_cursors_to_scope() -> TestResult {
    let Some(env) = setup("assets-pages").await? else {
        return Ok(());
    };
    let app = &env.app;
    let chat: Value = json_expect(
        app,
        Method::POST,
        "/v1/chats",
        &env.owner_token,
        Some(json!({"title": "Pages"})),
        StatusCode::CREATED,
    )
    .await?;
    let chat_id = id(&chat)?;
    let other_chat: Value = json_expect(
        app,
        Method::POST,
        "/v1/chats",
        &env.owner_token,
        Some(json!({"title": "Other"})),
        StatusCode::CREATED,
    )
    .await?;
    let other_chat_id = id(&other_chat)?;
    let message_id = Uuid::now_v7();
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    sqlx::query(
        "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content) \
         VALUES ($1, $2, $3, 1, 'user', '\"pages\"'::jsonb)",
    )
    .bind(message_id)
    .bind(env.tenant.as_uuid())
    .bind(chat_id)
    .execute(tx.conn())
    .await?;
    for index in 1..=30_i32 {
        let asset_id = Uuid::now_v7();
        let role = if index % 2 == 0 { "logo" } else { "screenshot" };
        let label = if index % 2 == 0 {
            format!("Brand logo {index:02}")
        } else {
            format!("Dashboard {index:02}")
        };
        sqlx::query(
            "INSERT INTO assets \
               (id, tenant_id, created_by_user_id, origin_kind, source_kind, source_id, \
                source_sha256, source_mime, source_byte_size, label, role, status) \
             VALUES ($1, $2, $3, 'chat', 'promotion', $1, $4, 'image/png', 10, $5, $6, 'ready')",
        )
        .bind(asset_id)
        .bind(env.tenant.as_uuid())
        .bind(env.owner.as_uuid())
        .bind("c".repeat(64))
        .bind(&label)
        .bind(role)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO asset_bindings \
               (id, tenant_id, asset_id, scope_kind, chat_id, message_id, allowed_use, created_by_user_id) \
             VALUES ($1, $2, $3, 'chat_message', $4, $5, 'place', $6)",
        )
        .bind(Uuid::now_v7())
        .bind(env.tenant.as_uuid())
        .bind(asset_id)
        .bind(chat_id)
        .bind(message_id)
        .bind(env.owner.as_uuid())
        .execute(tx.conn())
        .await?;
    }
    tx.commit().await?;

    let first = json_expect(
        app,
        Method::GET,
        &format!("/v1/chats/{chat_id}/assets"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(first["data"].as_array().map(Vec::len), Some(24));
    let cursor = first["nextCursor"]
        .as_str()
        .ok_or("first page needs nextCursor")?
        .to_owned();
    let second = json_expect(
        app,
        Method::GET,
        &format!("/v1/chats/{chat_id}/assets?cursor={cursor}"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(second["data"].as_array().map(Vec::len), Some(6));
    assert_eq!(second["nextCursor"], Value::Null);
    let first_ids: Vec<&str> = first["data"]
        .as_array()
        .ok_or("data")?
        .iter()
        .filter_map(|row| row["id"].as_str())
        .collect();
    let second_ids: Vec<&str> = second["data"]
        .as_array()
        .ok_or("data")?
        .iter()
        .filter_map(|row| row["id"].as_str())
        .collect();
    assert!(first_ids.iter().all(|id| !second_ids.contains(id)));

    let filtered = json_expect(
        app,
        Method::GET,
        &format!("/v1/chats/{chat_id}/assets?q=logo&role=logo"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(filtered["data"].as_array().map(Vec::len), Some(15));
    assert!(
        filtered["data"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(|row| row["role"] == "logo"))
    );
    let wrong_filter = call(
        app,
        Method::GET,
        &format!("/v1/chats/{chat_id}/assets?role=logo&cursor={cursor}"),
        &env.owner_token,
        None,
    )
    .await?;
    assert_eq!(wrong_filter.status(), StatusCode::BAD_REQUEST);
    let wrong_scope = call(
        app,
        Method::GET,
        &format!("/v1/chats/{other_chat_id}/assets?cursor={cursor}"),
        &env.owner_token,
        None,
    )
    .await?;
    assert_eq!(wrong_scope.status(), StatusCode::BAD_REQUEST);

    let catalog = json_expect(
        app,
        Method::GET,
        "/v1/asset-catalog",
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(catalog["data"].as_array().map(Vec::len), Some(24));
    let catalog_cursor = catalog["nextCursor"]
        .as_str()
        .ok_or("catalog nextCursor")?
        .to_owned();
    let catalog_next = json_expect(
        app,
        Method::GET,
        &format!("/v1/asset-catalog?cursor={catalog_cursor}"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert!(
        catalog_next["data"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    );

    let _ = std::fs::remove_dir_all(&env.storage_dir);
    Ok(())
}

pub(crate) fn confirm_token(value: &Value) -> TestResult<String> {
    value
        .pointer("/error/details/confirmToken")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| "approval_required response must include details.confirmToken".into())
}

pub(crate) async fn promotion_token(
    app: &Router,
    token: &str,
    project: Uuid,
    key: &str,
    asset_id: Uuid,
) -> TestResult<String> {
    let (status, value) = promote(app, token, project, key, json!({"assetId": asset_id})).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(
        value["error"]["code"],
        json!("approval_required"),
        "{value}"
    );
    confirm_token(&value)
}

pub(crate) async fn promote(
    app: &Router,
    token: &str,
    project: Uuid,
    key: &str,
    body: Value,
) -> TestResult<(StatusCode, Value)> {
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/v1/projects/{project}/assets"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("idempotency-key", key)
        .body(Body::from(body.to_string()))?;
    let res = app.clone().oneshot(req).await?;
    let status = res.status();
    let bytes = res.into_body().collect().await?.to_bytes();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok((status, value))
}

#[tokio::test]
async fn asset_selections_pins_rejections_and_save_path_wiring() -> TestResult {
    let Some(env) = setup("assets-pins").await? else {
        return Ok(());
    };
    let app = &env.app;
    let chat: Value = json_expect(
        app,
        Method::POST,
        "/v1/chats",
        &env.owner_token,
        Some(json!({"title": "Pins"})),
        StatusCode::CREATED,
    )
    .await?;
    let chat_id = id(&chat)?;
    let (asset_id, attachment) = asset_fixture(&env, &env.owner_token, chat_id).await?;
    let (second_asset, _) = asset_fixture(&env, &env.owner_token, chat_id).await?;

    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let run_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM chat_runs \
         WHERE tenant_id = $1 AND session_id = $2 AND user_id = $3 \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(env.tenant.as_uuid())
    .bind(chat_id)
    .bind(env.owner.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    let prism_id = Uuid::now_v7();
    seed_prism_version(
        &mut tx,
        env.tenant.as_uuid(),
        env.owner.as_uuid(),
        prism_id,
        1,
    )
    .await?;
    tx.commit().await?;
    let actor = principal(env.tenant, env.owner);

    // Unknown handle rejected.
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        let err = resolve_and_pin_version_assets(
            &mut tx,
            &actor,
            &VersionPinRequest {
                prism_id,
                version: 1,
                chat_id: Some(chat_id),
                run_id: Some(run_id),
                message_id: None,
                base_prism_id: None,
                base_version: None,
                selected_handles: vec!["asset:a99".to_owned()],
                require_source_access_for_base: false,
            },
        )
        .await
        .err()
        .ok_or("unknown handle must fail")?;
        assert_eq!(err.code, agents_kernel::ErrorCode::InvalidRequest);
    }

    // Reference-only asset rejected.
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        insert_turn_asset(
            &mut tx,
            env.tenant.as_uuid(),
            chat_id,
            run_id,
            env.owner.as_uuid(),
            None,
            "asset:a2",
            asset_id,
            "reference_only",
        )
        .await?;
        tx.commit().await?;
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        let err = resolve_and_pin_version_assets(
            &mut tx,
            &actor,
            &VersionPinRequest {
                prism_id,
                version: 1,
                chat_id: Some(chat_id),
                run_id: Some(run_id),
                message_id: None,
                base_prism_id: None,
                base_version: None,
                selected_handles: vec!["asset:a2".to_owned()],
                require_source_access_for_base: false,
            },
        )
        .await
        .err()
        .ok_or("reference-only asset must fail")?;
        assert_eq!(err.code, agents_kernel::ErrorCode::PermissionDenied);
    }

    // Foreign asset (another user's chat asset) rejected.
    let foreign_asset;
    {
        let peer_chat = Uuid::now_v7();
        let peer_run = Uuid::now_v7();
        let peer_message = Uuid::now_v7();
        foreign_asset = Uuid::now_v7();
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.peer)).await?;
        sqlx::query(
            "INSERT INTO chat_sessions (id, tenant_id, user_id, title) VALUES ($1, $2, $3, 'Peer')",
        )
        .bind(peer_chat)
        .bind(env.tenant.as_uuid())
        .bind(env.peer.as_uuid())
        .execute(tx.conn())
        .await?;
        insert_run(
            &mut tx,
            env.tenant.as_uuid(),
            peer_chat,
            env.peer.as_uuid(),
            peer_run,
        )
        .await?;
        sqlx::query(
            "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content) \
             VALUES ($1, $2, $3, 1, 'user', '\"hi\"'::jsonb)",
        )
        .bind(peer_message)
        .bind(env.tenant.as_uuid())
        .bind(peer_chat)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO assets \
               (id, tenant_id, created_by_user_id, origin_kind, source_kind, source_id, \
                source_sha256, source_mime, source_byte_size, label, status) \
             VALUES ($1, $2, $3, 'chat', 'chat_attachment', $1, $4, 'image/png', 10, 'peer', 'ready')",
        )
        .bind(foreign_asset)
        .bind(env.tenant.as_uuid())
        .bind(env.peer.as_uuid())
        .bind("a".repeat(64))
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO asset_renditions \
               (id, tenant_id, asset_id, variant, normalization_revision, mime, width, height, \
                byte_size, sha256, object_key) \
             VALUES ($1, $2, $3, 'canonical', 1, 'image/png', 1, 1, 10, $4, 'k')",
        )
        .bind(Uuid::now_v7())
        .bind(env.tenant.as_uuid())
        .bind(foreign_asset)
        .bind("a".repeat(64))
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO asset_bindings \
               (id, tenant_id, asset_id, scope_kind, chat_id, message_id, allowed_use, created_by_user_id) \
             VALUES ($1, $2, $3, 'chat_message', $4, $5, 'place', $6)",
        )
        .bind(Uuid::now_v7())
        .bind(env.tenant.as_uuid())
        .bind(foreign_asset)
        .bind(peer_chat)
        .bind(peer_message)
        .bind(env.peer.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let foreign_run = Uuid::now_v7();
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        insert_run(
            &mut tx,
            env.tenant.as_uuid(),
            chat_id,
            env.owner.as_uuid(),
            foreign_run,
        )
        .await?;
        insert_turn_asset(
            &mut tx,
            env.tenant.as_uuid(),
            chat_id,
            foreign_run,
            env.owner.as_uuid(),
            None,
            "asset:a3",
            foreign_asset,
            "place",
        )
        .await?;
        let err = resolve_and_pin_version_assets(
            &mut tx,
            &actor,
            &VersionPinRequest {
                prism_id,
                version: 1,
                chat_id: Some(chat_id),
                run_id: Some(foreign_run),
                message_id: None,
                base_prism_id: None,
                base_version: None,
                selected_handles: vec!["asset:a3".to_owned()],
                require_source_access_for_base: false,
            },
        )
        .await
        .err()
        .ok_or("foreign asset must fail")?;
        assert_eq!(err.code, agents_kernel::ErrorCode::NotFound);
    }
    let _ = foreign_asset;

    // Incognito asset rejected.
    {
        let incog_chat = Uuid::now_v7();
        let incog_run = Uuid::now_v7();
        let incog_asset = Uuid::now_v7();
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        sqlx::query(
            "INSERT INTO chat_sessions (id, tenant_id, user_id, title, is_incognito, expires_at) \
             VALUES ($1, $2, $3, 'Incog', true, now() + INTERVAL '1 hour')",
        )
        .bind(incog_chat)
        .bind(env.tenant.as_uuid())
        .bind(env.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        insert_run(
            &mut tx,
            env.tenant.as_uuid(),
            incog_chat,
            env.owner.as_uuid(),
            incog_run,
        )
        .await?;
        sqlx::query(
            "INSERT INTO assets \
               (id, tenant_id, created_by_user_id, origin_kind, source_kind, source_id, \
                source_sha256, source_mime, source_byte_size, label, status) \
             VALUES ($1, $2, $3, 'chat', 'promotion', $1, $4, 'image/png', 10, 'incog', 'ready')",
        )
        .bind(incog_asset)
        .bind(env.tenant.as_uuid())
        .bind(env.owner.as_uuid())
        .bind("b".repeat(64))
        .execute(tx.conn())
        .await?;
        insert_turn_asset(
            &mut tx,
            env.tenant.as_uuid(),
            incog_chat,
            incog_run,
            env.owner.as_uuid(),
            None,
            "asset:a4",
            incog_asset,
            "place",
        )
        .await?;
        tx.commit().await?;
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        let err = resolve_and_pin_version_assets(
            &mut tx,
            &actor,
            &VersionPinRequest {
                prism_id,
                version: 1,
                chat_id: Some(incog_chat),
                run_id: Some(incog_run),
                message_id: None,
                base_prism_id: None,
                base_version: None,
                selected_handles: vec!["asset:a4".to_owned()],
                require_source_access_for_base: false,
            },
        )
        .await
        .err()
        .ok_or("incognito asset must fail")?;
        assert_eq!(err.code, agents_kernel::ErrorCode::NotFound);
    }

    // Valid selection inserts an immutable pin and carries forward on a later version.
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        insert_turn_asset(
            &mut tx,
            env.tenant.as_uuid(),
            chat_id,
            run_id,
            env.owner.as_uuid(),
            None,
            "asset:a1",
            asset_id,
            "place",
        )
        .await?;
        tx.commit().await?;
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        let pins = resolve_and_pin_version_assets(
            &mut tx,
            &actor,
            &VersionPinRequest {
                prism_id,
                version: 1,
                chat_id: Some(chat_id),
                run_id: Some(run_id),
                message_id: None,
                base_prism_id: None,
                base_version: None,
                selected_handles: vec!["asset:a1".to_owned()],
                require_source_access_for_base: false,
            },
        )
        .await
        .map_err(|error| error.code.as_str())?;
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].asset_id, Some(asset_id));
        let digest: String = sqlx::query_scalar(
            "SELECT digest FROM prism_version_assets \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1 AND handle = 'asset:a1'",
        )
        .bind(env.tenant.as_uuid())
        .bind(prism_id)
        .fetch_one(tx.conn())
        .await?;
        assert_eq!(digest.len(), 64);
        tx.commit().await?;
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        let update = sqlx::query(
            "UPDATE prism_version_assets SET digest = 'x' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(env.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await;
        assert!(update.is_err(), "pin rows must be immutable");
        drop(tx);
    }
    {
        let base_run = Uuid::now_v7();
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        insert_run(
            &mut tx,
            env.tenant.as_uuid(),
            chat_id,
            env.owner.as_uuid(),
            base_run,
        )
        .await?;
        sqlx::query(
            "INSERT INTO prism_versions (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, created_at) \
             VALUES ($1, $2, $3, 2, 'k2', 'h2', '<html>2</html>', now())",
        )
        .bind(Uuid::now_v7())
        .bind(env.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        let pins = resolve_and_pin_version_assets(
            &mut tx,
            &actor,
            &VersionPinRequest {
                prism_id,
                version: 2,
                chat_id: Some(chat_id),
                run_id: Some(base_run),
                message_id: None,
                base_prism_id: None,
                base_version: Some(1),
                selected_handles: Vec::new(),
                require_source_access_for_base: false,
            },
        )
        .await
        .map_err(|error| error.code.as_str())?;
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].handle, "asset:a1");
        // Reusing the same handle for different bytes is rejected.
        let rebind_run = Uuid::now_v7();
        insert_run(
            &mut tx,
            env.tenant.as_uuid(),
            chat_id,
            env.owner.as_uuid(),
            rebind_run,
        )
        .await?;
        insert_turn_asset(
            &mut tx,
            env.tenant.as_uuid(),
            chat_id,
            rebind_run,
            env.owner.as_uuid(),
            None,
            "asset:a1",
            second_asset,
            "place",
        )
        .await?;
        sqlx::query(
            "INSERT INTO prism_versions (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, created_at) \
             VALUES ($1, $2, $3, 3, 'k3', 'h3', '<html>3</html>', now())",
        )
        .bind(Uuid::now_v7())
        .bind(env.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        let error = resolve_and_pin_version_assets(
            &mut tx,
            &actor,
            &VersionPinRequest {
                prism_id,
                version: 3,
                chat_id: Some(chat_id),
                run_id: Some(rebind_run),
                message_id: None,
                base_prism_id: None,
                base_version: Some(1),
                selected_handles: vec!["asset:a1".to_owned()],
                require_source_access_for_base: false,
            },
        )
        .await
        .err()
        .ok_or("handle rebind must fail")?;
        assert_eq!(error.code, agents_kernel::ErrorCode::Conflict);
        tx.rollback().await?;
    }

    // Manual save path (`prism_save.rs`) resolves the turn's pinned handle from turn_assets.
    let assistant_message = Uuid::now_v7();
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        let seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM chat_messages WHERE session_id = $1",
        )
        .bind(chat_id)
        .fetch_one(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_messages \
               (id, tenant_id, session_id, seq, role, content, status, prism_draft_ordinals) \
             VALUES ($1, $2, $3, $4, 'assistant', $5, 'active', '{}')",
        )
        .bind(assistant_message)
        .bind(env.tenant.as_uuid())
        .bind(chat_id)
        .bind(seq)
        .bind(serde_json::to_value(
            "<html><body><img src=\"asset:a1\"></body></html>",
        )?)
        .execute(tx.conn())
        .await?;
        let manual_run = Uuid::now_v7();
        insert_run(
            &mut tx,
            env.tenant.as_uuid(),
            chat_id,
            env.owner.as_uuid(),
            manual_run,
        )
        .await?;
        insert_turn_asset(
            &mut tx,
            env.tenant.as_uuid(),
            chat_id,
            manual_run,
            env.owner.as_uuid(),
            Some(assistant_message),
            "asset:a1",
            asset_id,
            "place",
        )
        .await?;
        tx.commit().await?;
    }
    let saved = json_expect(
        app,
        Method::POST,
        &format!("/v1/chats/{chat_id}/prisms/save"),
        &env.owner_token,
        Some(json!({
            "messageId": assistant_message,
            "ordinal": 0,
            "fence": {
                "kind": "html",
                "title": "Asset page",
                "body": "<html><body><img src=\"asset:a1\"></body></html>"
            }
        })),
        StatusCode::OK,
    )
    .await?;
    let saved_prism: Uuid =
        serde_json::from_value(saved.get("prismId").cloned().ok_or("missing prismId")?)?;
    let saved_version = saved["occurrence"]["version"].as_i64().ok_or("version")?;
    let version_assets = json_expect(
        app,
        Method::GET,
        &format!("/v1/prisms/{saved_prism}/versions/{saved_version}/assets"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(version_assets["data"].as_array().map(Vec::len), Some(1));
    assert_eq!(version_assets["data"][0]["handle"], json!("asset:a1"));
    assert_eq!(version_assets["data"][0]["isAvailable"], json!(true));
    assert!(!version_assets.to_string().contains("objectKey"));
    for denied in [&env.peer_token, &env.outsider_token] {
        let res = call(
            app,
            Method::GET,
            &format!("/v1/prisms/{saved_prism}/versions/{saved_version}/assets"),
            denied,
            None,
        )
        .await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    // Explicit source-file deletion with a live pin needs the impact token and a choice.
    let conflict = call(
        app,
        Method::DELETE,
        &format!("/v1/files/{attachment}"),
        &env.owner_token,
        None,
    )
    .await?;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let conflict_body: Value = body_json(conflict).await?;
    assert_eq!(
        conflict_body["error"]["code"],
        json!("approval_required"),
        "{conflict_body}"
    );
    assert!(
        conflict_body["error"]["details"]["livePins"]
            .as_i64()
            .unwrap_or(0)
            >= 1
    );
    assert!(
        conflict_body
            .pointer("/error/details/audience/fingerprint")
            .and_then(Value::as_str)
            .is_some()
    );
    let delete_token = confirm_token(&conflict_body)?;
    let kept = call(
        app,
        Method::DELETE,
        &format!("/v1/files/{attachment}?assetPins=keep&confirmToken={delete_token}"),
        &env.owner_token,
        None,
    )
    .await?;
    assert_eq!(kept.status(), StatusCode::NO_CONTENT);
    // Chat discovery is gone, but the saved version keeps the disclosed rendition.
    let chat_assets = json_expect(
        app,
        Method::GET,
        &format!("/v1/chats/{chat_id}/assets"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert!(
        !chat_assets["data"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == json!(asset_id)))
    );
    let version_still = json_expect(
        app,
        Method::GET,
        &format!("/v1/prisms/{saved_prism}/versions/{saved_version}/assets"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(version_still["data"][0]["isAvailable"], json!(true));

    // Revocation blocks delivery on the version immediately and cleanup waits for pin release.
    let revoke_challenge = call(
        app,
        Method::POST,
        &format!("/v1/assets/{asset_id}/revoke"),
        &env.owner_token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(revoke_challenge.status(), StatusCode::CONFLICT);
    let revoke_challenge_body: Value = body_json(revoke_challenge).await?;
    let revoke_token = confirm_token(&revoke_challenge_body)?;
    let revoked = call(
        app,
        Method::POST,
        &format!("/v1/assets/{asset_id}/revoke"),
        &env.owner_token,
        Some(json!({"confirmToken": revoke_token})),
    )
    .await?;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    let unavailable = json_expect(
        app,
        Method::GET,
        &format!("/v1/prisms/{saved_prism}/versions/{saved_version}/assets"),
        &env.owner_token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(unavailable["data"][0]["isAvailable"], json!(false));
    let _ = agents_worker::files::purge_tenant_rows(&env.maint, env.tenant).await?;
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let still_there: i64 = sqlx::query_scalar("SELECT count(*) FROM assets WHERE id = $1")
        .bind(asset_id)
        .fetch_one(tx.conn())
        .await?;
    assert_eq!(
        still_there, 1,
        "pin keeps revoked asset rows before release"
    );
    tx.commit().await?;

    // Erasure overrides retention: revokes and removes even pinned assets in one sweep.
    let erased =
        agents_worker::erasure::revoke_and_purge_tenant_assets(&env.maint, env.tenant).await?;
    assert!(
        erased >= 1,
        "erasure deletes tenant assets including pinned ones"
    );
    let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
    let any_assets: i64 = sqlx::query_scalar("SELECT count(*) FROM assets WHERE tenant_id = $1")
        .bind(env.tenant.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    let any_pins: i64 =
        sqlx::query_scalar("SELECT count(*) FROM prism_version_assets WHERE tenant_id = $1")
            .bind(env.tenant.as_uuid())
            .fetch_one(tx.conn())
            .await?;
    tx.commit().await?;
    assert_eq!(any_assets, 0);
    assert_eq!(any_pins, 0);

    let _ = std::fs::remove_dir_all(&env.storage_dir);
    Ok(())
}
