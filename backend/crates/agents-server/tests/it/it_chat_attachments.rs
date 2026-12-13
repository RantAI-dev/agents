//! Live PostgreSQL 18 integration tests for S3/local chat attachments, user+tenant isolation,
//! hybrid PDF/text extraction, and multimodal OpenAI vision payload routing.
use crate::common::*;

use std::error::Error;
use std::sync::{Arc, Mutex};

use agents_db::DbPool;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{TenantId, UserId};
use agents_server::storage::{ObjectStore, S3Config};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// Minimal valid 1x1 red PNG image (67 bytes).
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// Starts a loopback OpenAI-compatible stub that records the last JSON request body and streams
/// one assistant delta back so tests prove multimodal `image_url` + auto vision routing end-to-end.
async fn spawn_stub_llm() -> TestResult<(String, Arc<Mutex<Option<Value>>>)> {
    let captured: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let state = Arc::clone(&captured);
    let stub = Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |axum::Json(payload): axum::Json<Value>| {
            let slot = Arc::clone(&state);
            async move {
                if let Ok(mut guard) = slot.lock() {
                    *guard = Some(payload);
                }
                let sse = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Analyzed your attachment.\"}}]}\n\n",
                    "data: [DONE]\n\n"
                );
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    sse,
                )
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, stub).await;
    });
    Ok((format!("http://{addr}/v1"), captured))
}

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    auth: Option<&str>,
    body: Option<Value>,
) -> TestResult<Response> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(auth) = auth {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {auth}"));
    }
    let bytes = body
        .map(|value| serde_json::to_vec(&value))
        .transpose()?
        .unwrap_or_default();
    Ok(app
        .clone()
        .oneshot(builder.body(Body::from(bytes))?)
        .await?)
}

fn field_id(value: &Value) -> TestResult<Uuid> {
    Ok(serde_json::from_value(
        value.get("id").ok_or("missing id")?.clone(),
    )?)
}

#[tokio::test]
async fn chat_attachments_enforce_isolation_and_route_multimodal_vision() -> TestResult {
    let (Ok(migrator_url), Ok(app_url)) = (
        std::env::var("MIGRATOR_DATABASE_URL"),
        std::env::var("DATABASE_URL"),
    ) else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 4).await?;

    let tenant = TenantId::new();
    let other_tenant = TenantId::new();
    let owner = UserId::new();
    let peer = UserId::new();
    let outsider = UserId::new();

    for id in [tenant, other_tenant] {
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Attach Test')")
            .bind(id.as_uuid())
            .bind(format!("attach-{id}"))
            .execute(migrator.raw_pool())
            .await?;
    }
    for user in [owner, peer, outsider] {
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Attach User')")
            .bind(user.as_uuid())
            .bind(format!("attach-{user}@example.test"))
            .execute(migrator.raw_pool())
            .await?;
    }
    for (tenant_id, users) in [(tenant, vec![owner, peer]), (other_tenant, vec![outsider])] {
        let mut tx = pool.begin_tenant(tenant_id, None).await?;
        let role = RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()]).await?;
        for user in users {
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
                 VALUES ($1, $2, $3, 'admin')",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id.as_uuid())
            .bind(user.as_uuid())
            .execute(tx.conn())
            .await?;
            RbacStore::assign_role(&mut tx, user, role, None).await?;
            RbacStore::upsert_resource_grant(
                &mut tx,
                "tenant",
                tenant_id.as_uuid(),
                PrincipalKind::User,
                user.as_uuid(),
                AccessLevel::Admin,
            )
            .await?;
        }
        tx.commit().await?;
    }

    let owner_token = token(&pool, tenant, owner).await?;
    let peer_token = token(&pool, tenant, peer).await?;
    let outsider_token = token(&pool, other_tenant, outsider).await?;

    let (stub_url, captured) = spawn_stub_llm().await?;
    let storage_dir = std::env::temp_dir().join(format!("rantai-it-files-{}", Uuid::now_v7()));
    let (app, openapi) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        llm_base_url: Some(Arc::from(stub_url)),
        llm_api_key: Some(Arc::from("stub-key")),
        llm_default_model: Arc::from("hy4-flash"),
        storage: ObjectStore::local(&storage_dir),
        ..AppState::default()
    });
    assert!(openapi.paths.paths.contains_key("/v1/files"));
    assert!(openapi.paths.paths.contains_key("/v1/files/{id}/content"));
    assert!(openapi.paths.paths.contains_key("/v1/files/{id}"));

    // 1. Reject unsupported executable binary magic bytes.
    let bad = call(
        &app,
        Method::POST,
        "/v1/files",
        Some(&owner_token),
        Some(json!({
            "filename": "payload.bin",
            "dataBase64": STANDARD.encode(b"\x7fELF\x00\x01\x02\x03")
        })),
    )
    .await?;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // 2. Upload PNG image.
    let png_res = call(
        &app,
        Method::POST,
        "/v1/files",
        Some(&owner_token),
        Some(json!({
            "filename": "architecture.png",
            "dataBase64": STANDARD.encode(TINY_PNG)
        })),
    )
    .await?;
    assert_eq!(png_res.status(), StatusCode::CREATED);
    let png_dto: Value = serde_json::from_slice(&png_res.into_body().collect().await?.to_bytes())?;
    assert_eq!(png_dto.get("kind"), Some(&json!("image")));
    assert_eq!(png_dto.get("mimeType"), Some(&json!("image/png")));
    let png_id: Uuid = serde_json::from_value(png_dto.get("id").ok_or("missing id")?.clone())?;
    let content_path = format!("/v1/files/{png_id}/content");

    // 3. Owner downloads exact bytes with sandboxed security headers; peer & outsider get 404.
    let dl = call(&app, Method::GET, &content_path, Some(&owner_token), None).await?;
    assert_eq!(dl.status(), StatusCode::OK);
    assert_eq!(
        dl.headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let dl_bytes = dl.into_body().collect().await?.to_bytes();
    assert_eq!(dl_bytes.as_ref(), TINY_PNG);

    for denied in [&peer_token, &outsider_token] {
        let res = call(&app, Method::GET, &content_path, Some(denied), None).await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    // 4. Upload UTF-8 markdown note.
    let note_text = "Q4 target latency is 120ms p95 across Jakarta edge.";
    let txt_res = call(
        &app,
        Method::POST,
        "/v1/files",
        Some(&owner_token),
        Some(json!({
            "filename": "q4-targets.md",
            "dataBase64": STANDARD.encode(note_text.as_bytes())
        })),
    )
    .await?;
    assert_eq!(txt_res.status(), StatusCode::CREATED);
    let txt_dto: Value = serde_json::from_slice(&txt_res.into_body().collect().await?.to_bytes())?;
    assert_eq!(txt_dto.get("kind"), Some(&json!("text")));
    let txt_id: Uuid = serde_json::from_value(txt_dto.get("id").ok_or("missing id")?.clone())?;

    // 5. Create chat and send multimodal turn with attachmentIds + model="auto".
    let chat_res = call(
        &app,
        Method::POST,
        "/v1/chats",
        Some(&owner_token),
        Some(json!({"title": "Multimodal check"})),
    )
    .await?;
    assert_eq!(chat_res.status(), StatusCode::CREATED);
    let chat_dto: Value =
        serde_json::from_slice(&chat_res.into_body().collect().await?.to_bytes())?;
    let chat_id: Uuid =
        serde_json::from_value(chat_dto.get("id").ok_or("missing chat id")?.clone())?;

    let msg_res = call(
        &app,
        Method::POST,
        &format!("/v1/chats/{chat_id}/messages"),
        Some(&owner_token),
        Some(json!({
            "content": "Summarize both files",
            "model": "auto",
            "attachmentIds": [png_id, txt_id]
        })),
    )
    .await?;
    assert_eq!(msg_res.status(), StatusCode::OK);
    let sse = String::from_utf8(msg_res.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(sse.contains("Analyzed your attachment."), "sse={sse}");

    // 6. Verify the stub LLM received auto-routed vision model (`hy4`), extracted text in system
    // prompt, and OpenAI multimodal `image_url` content array on the user message.
    let req_body = captured
        .lock()
        .map_err(|_| "lock poisoned")?
        .clone()
        .ok_or("stub LLM was never called")?;
    assert_eq!(req_body.get("model"), Some(&json!("hy4")));
    let messages = req_body
        .get("messages")
        .and_then(Value::as_array)
        .ok_or("missing messages")?;
    let system_text = messages
        .first()
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        system_text.contains("120ms p95 across Jakarta edge"),
        "expected extracted text in system prompt, got: {system_text}"
    );
    let user_parts = messages
        .last()
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .ok_or("expected multimodal user content array")?;
    assert_eq!(user_parts.len(), 2);
    let img_url = user_parts
        .get(1)
        .and_then(|p| p.pointer("/image_url/url"))
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        img_url.starts_with("data:image/png;base64,"),
        "expected data URL image_url, got: {img_url}"
    );

    // 7. Persisted chat detail returns structured attachments on the user message.
    let detail_res = call(
        &app,
        Method::GET,
        &format!("/v1/chats/{chat_id}"),
        Some(&owner_token),
        None,
    )
    .await?;
    assert_eq!(detail_res.status(), StatusCode::OK);
    let detail: Value =
        serde_json::from_slice(&detail_res.into_body().collect().await?.to_bytes())?;
    let persisted_attachments = detail
        .pointer("/messages/0/attachments")
        .and_then(Value::as_array)
        .ok_or("missing persisted attachments")?;
    assert_eq!(persisted_attachments.len(), 2);
    assert_eq!(
        persisted_attachments
            .first()
            .and_then(|a| a.get("filename")),
        Some(&json!("architecture.png"))
    );

    // A file uploaded before Incognito was switched on or off follows the chat it is sent in.
    for incognito in [true, false] {
        let uploaded = call(
            &app,
            Method::POST,
            "/v1/files",
            Some(&owner_token),
            Some(json!({
                "filename": "note.png",
                "dataBase64": STANDARD.encode(TINY_PNG),
                "isIncognito": !incognito
            })),
        )
        .await?;
        let uploaded: Value =
            serde_json::from_slice(&uploaded.into_body().collect().await?.to_bytes())?;
        let file: Uuid = serde_json::from_value(uploaded.get("id").ok_or("file id")?.clone())?;
        let chat = call(
            &app,
            Method::POST,
            "/v1/chats",
            Some(&owner_token),
            Some(json!({ "title": "Toggle", "isIncognito": incognito })),
        )
        .await?;
        let chat: Value = serde_json::from_slice(&chat.into_body().collect().await?.to_bytes())?;
        let chat = field_id(&chat)?;
        let sent = call(
            &app,
            Method::POST,
            &format!("/v1/chats/{chat}/messages"),
            Some(&owner_token),
            Some(json!({ "content": "look", "attachmentIds": [file] })),
        )
        .await?;
        assert_eq!(sent.status(), StatusCode::OK);
        sent.into_body().collect().await?;
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        // The same moment as the chat, not merely some expiry: a file must not outlive it.
        let kept: (Option<Uuid>, bool, bool) = sqlx::query_as(
            "SELECT f.chat_id, f.is_incognito, f.expires_at IS NOT DISTINCT FROM s.expires_at \
             FROM chat_attachments f JOIN chat_sessions s ON s.id = f.chat_id WHERE f.id = $1",
        )
        .bind(file)
        .fetch_one(tx.conn())
        .await?;
        assert_eq!(kept, (Some(chat), incognito, true));
    }

    // 8. Delete isolation: outsider gets 404, owner gets 204, subsequent GET gets 404.
    let del_denied = call(
        &app,
        Method::DELETE,
        &format!("/v1/files/{png_id}"),
        Some(&outsider_token),
        None,
    )
    .await?;
    assert_eq!(del_denied.status(), StatusCode::NOT_FOUND);

    let del_ok = call(
        &app,
        Method::DELETE,
        &format!("/v1/files/{png_id}"),
        Some(&owner_token),
        None,
    )
    .await?;
    assert_eq!(del_ok.status(), StatusCode::NO_CONTENT);

    let after_del = call(&app, Method::GET, &content_path, Some(&owner_token), None).await?;
    assert_eq!(after_del.status(), StatusCode::NOT_FOUND);

    let _ = tokio::fs::remove_dir_all(&storage_dir).await;
    Ok(())
}

/// Every handler deletes the object itself for speed. When the store refuses, the key has to be in
/// `object_deletions`, whether a row named it or the upload never got that far.
#[tokio::test]
async fn a_refusing_store_never_loses_a_key() -> TestResult {
    let (Some((migrator_url, app_url)), Ok(maintenance_url)) =
        (pg_urls(), std::env::var("MAINTENANCE_DATABASE_URL"))
    else {
        assert!(
            std::env::var("CI").is_err(),
            "the three database URLs must be set in CI"
        );
        return Ok(());
    };
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    // The worker's `file_deletion` tests sweep every tenant, this one included, under this lock.
    let mut lock = migrator.raw_pool().begin().await?;
    sqlx::raw_sql("SET LOCAL lock_timeout = 0; SELECT pg_advisory_xact_lock(4800048)")
        .execute(&mut *lock)
        .await?;
    let pool = DbPool::connect(&app_url, 4).await?;
    let maintenance = DbPool::connect(&maintenance_url, 1).await?;

    let (tenant, user) = (TenantId::new(), UserId::new());
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Refusing store')")
        .bind(tenant.as_uuid())
        .bind(format!("refusing-{tenant}"))
        .execute(migrator.raw_pool())
        .await?;
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Owner')")
        .bind(user.as_uuid())
        .bind(format!("refusing-{user}@example.test"))
        .execute(migrator.raw_pool())
        .await?;
    let mut tx = pool.begin_tenant(tenant, None).await?;
    sqlx::query(
        "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
         VALUES ($1, $2, $3, 'admin')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let token = token(&pool, tenant, user).await?;

    let app_on = |storage: ObjectStore| {
        build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            storage,
            ..AppState::default()
        })
        .0
    };
    let queued = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT object_key FROM object_deletions WHERE tenant_id = $1 ORDER BY created_at",
        )
        .bind(tenant.as_uuid())
        .fetch_all(maintenance.raw_pool())
        .await
    };
    let storage_dir = std::env::temp_dir().join(format!("rantai-it-refusing-{}", Uuid::now_v7()));
    let working = app_on(ObjectStore::local(&storage_dir));
    // Nothing listens on port 1, so every request fails.
    let refusing = app_on(ObjectStore::s3(S3Config {
        endpoint: "http://127.0.0.1:1".to_owned(),
        bucket: "b".to_owned(),
        region: "us-east-1".to_owned(),
        access_key: "k".to_owned(),
        secret_key: "s".to_owned(),
    })?);

    let uploaded = call(
        &working,
        Method::POST,
        "/v1/files",
        Some(&token),
        Some(json!({ "filename": "cv.png", "dataBase64": STANDARD.encode(TINY_PNG) })),
    )
    .await?;
    assert_eq!(uploaded.status(), StatusCode::CREATED);
    let uploaded: Value =
        serde_json::from_slice(&uploaded.into_body().collect().await?.to_bytes())?;
    let file = field_id(&uploaded)?;
    assert!(queued().await?.is_empty());

    let deleted = call(
        &refusing,
        Method::DELETE,
        &format!("/v1/files/{file}"),
        Some(&token),
        None,
    )
    .await?;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    let file_key = format!("tenants/{tenant}/files/{file}/cv.png");
    assert_eq!(queued().await?, [file_key]);

    let photo = json!({ "dataBase64": STANDARD.encode(TINY_PNG) });
    let refused = call(
        &refusing,
        Method::PUT,
        "/v1/me/avatar",
        Some(&token),
        Some(photo.clone()),
    )
    .await?;
    assert_eq!(refused.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let keys = queued().await?;
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert!(
        keys.last()
            .is_some_and(|key| key.starts_with(&format!("tenants/{tenant}/avatars/"))),
        "{keys:?}"
    );

    let stored = call(
        &working,
        Method::PUT,
        "/v1/me/avatar",
        Some(&token),
        Some(photo),
    )
    .await?;
    assert_eq!(stored.status(), StatusCode::OK);
    assert_eq!(queued().await?.len(), 2, "a stored photo queues nothing");

    let refused = call(
        &refusing,
        Method::POST,
        "/v1/files",
        Some(&token),
        Some(json!({ "filename": "cv.png", "dataBase64": STANDARD.encode(TINY_PNG) })),
    )
    .await?;
    assert_eq!(refused.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let keys = queued().await?;
    assert_eq!(keys.len(), 3, "{keys:?}");
    assert!(
        keys.last()
            .is_some_and(|key| key.starts_with(&format!("tenants/{tenant}/files/"))
                && key.ends_with("/cv.png")),
        "{keys:?}"
    );

    let _ = tokio::fs::remove_dir_all(&storage_dir).await;
    Ok(())
}
