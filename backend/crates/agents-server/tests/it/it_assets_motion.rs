//! Motion adapter acceptance for shared assets (spec §5, §10 A05/A06/A08/A09/A15).
#![allow(
    clippy::indexing_slicing,
    reason = "integration test reads fixed JSON fixture pointers"
)]

use std::error::Error;
use std::sync::{Arc, Mutex};

use crate::common::*;
use crate::it_assets::{Env, drain_asset_jobs, setup, upload_png};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn sse_text(text: &str) -> String {
    let escaped = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_owned());
    let chunk = format!("{{\"choices\":[{{\"delta\":{{\"content\":{escaped}}}}}]}}");
    let done = json!({"choices": [{"delta": {}, "finish_reason": "stop"}]});
    let usage = json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 5}});
    format!("data: {chunk}\n\ndata: {done}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
}

struct Stub {
    base_url: String,
    replies: Arc<Mutex<std::collections::VecDeque<String>>>,
}

impl Stub {
    async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let replies: Arc<Mutex<std::collections::VecDeque<String>>> =
            Arc::new(Mutex::new(std::collections::VecDeque::new()));
        let queued = Arc::clone(&replies);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let replies = Arc::clone(&queued);
                tokio::spawn(async move {
                    let Some(body) = read_http_body(&mut stream).await else {
                        return;
                    };
                    let frame = if body.contains("\"response_format\"") {
                        sse_text(
                            &json!({
                                "standaloneQuery": "standalone",
                                "route": {"candidates": [], "switch": false},
                                "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
                            })
                            .to_string(),
                        )
                    } else {
                        let reply = replies
                            .lock()
                            .ok()
                            .and_then(|mut queue| queue.pop_front())
                            .unwrap_or_else(|| sse_text("ok"));
                        sse_text(&reply)
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        frame.len(),
                        frame
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.flush().await;
                });
            }
        });
        Ok(Self {
            base_url: format!("http://{addr}"),
            replies,
        })
    }

    fn enqueue(&self, text: &str) -> TestResult<()> {
        self.replies
            .lock()
            .map_err(|_| "reply queue lock")?
            .push_back(text.to_owned());
        Ok(())
    }
}

async fn enter_render_child(name: &str) -> TestResult<bool> {
    let dir = std::env::temp_dir().join(format!("assets-motion-{}", Uuid::now_v7()));
    let script = fake_motion_renderer(&dir)?;
    let envs = vec![
        ("MOTION_RENDER_BIN", script.to_string_lossy().into_owned()),
        ("MOTION_RENDER_SKIP_SELFTEST", "1".to_owned()),
        ("MOTION_RENDER_TIMEOUT_MS", "30000".to_owned()),
    ];
    let child = enter_child_with_env(name, "ASSETS_MOTION_RENDER_CHILD", &envs).await?;
    if !child {
        let _ = std::fs::remove_dir_all(&dir);
    }
    Ok(child)
}

struct App {
    env: Env,
    app: Router,
    _stub: Stub,
}

impl App {
    async fn new(label: &str) -> TestResult<Option<Self>> {
        let Some(env) = setup(label).await? else {
            return Ok(None);
        };
        let stub = Stub::spawn().await?;
        let state = AppState {
            db: Some(env.pool.clone()),
            storage: env.store.clone(),
            llm_base_url: Some(Arc::from(stub.base_url.as_str())),
            llm_default_model: Arc::from("stub-model"),
            ..AppState::default()
        };
        let (app, _) = build_router_and_openapi(state);
        Ok(Some(Self {
            env,
            app,
            _stub: stub,
        }))
    }

    fn stub(&self) -> &Stub {
        &self._stub
    }

    async fn create_chat(&self, title: &str) -> TestResult<Uuid> {
        let chat = json_expect(
            &self.app,
            Method::POST,
            "/v1/chats",
            &self.env.owner_token,
            Some(json!({"title": title})),
            StatusCode::CREATED,
        )
        .await?;
        id(&chat)
    }

    async fn post_message(&self, chat: Uuid, body: Value) -> TestResult<String> {
        let res = call(
            &self.app,
            Method::POST,
            &format!("/v1/chats/{chat}/messages"),
            &self.env.owner_token,
            Some(body),
        )
        .await?;
        assert_eq!(res.status(), StatusCode::OK);
        body_text(res).await
    }

    async fn request_draft(&self, chat: Uuid, storyboard_id: Uuid) -> TestResult<Value> {
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!(
                "/v1/chats/{chat}/motion/storyboards/{storyboard_id}/draft"
            ))
            .header(header::CONTENT_TYPE, "application/json")
            .header(
                header::AUTHORIZATION,
                format!("Bearer {}", self.env.owner_token),
            )
            .header("Idempotency-Key", format!("draft-{}", Uuid::now_v7()))
            .body(Body::from(serde_json::to_vec(
                &json!({"expectedRevision": 1}),
            )?))?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let text = String::from_utf8(response.into_body().collect().await?.to_bytes().to_vec())?;
        assert_eq!(status, StatusCode::ACCEPTED, "{text}");
        Ok(serde_json::from_str(&text)?)
    }

    async fn wait_storyboard(&self, chat: Uuid, storyboard_id: Uuid) -> TestResult<Value> {
        for _ in 0..400 {
            let value = json_expect(
                &self.app,
                Method::GET,
                &format!("/v1/chats/{chat}/motion/storyboards/{storyboard_id}"),
                &self.env.owner_token,
                None,
                StatusCode::OK,
            )
            .await?;
            let state = value
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if state != "building" {
                return Ok(value);
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        Err("storyboard never settled".into())
    }
}

fn motion_artifact(handle: &str) -> String {
    let storyboard = json!({
        "title": "Launch film",
        "shots": [
            {
                "id": "reveal",
                "copy": "Bright by nature.",
                "durationFrames": 90,
                "assetRefs": [handle],
                "notes": "logo"
            },
            {
                "id": "second",
                "copy": "Finish on the pack.",
                "durationFrames": 90,
                "assetRefs": [],
                "notes": "end"
            }
        ],
        "audio": {"choice": "none", "fileId": null, "title": null, "license": null},
        "assumptions": ["approved asset"]
    });
    format!(
        "<rantai-artifact id=\"launch-film\" kind=\"motion\" title=\"Launch film\">{storyboard}</rantai-artifact>"
    )
}

fn scene_for_asset(file_id: Uuid) -> String {
    json!({
        "schema": 1,
        "width": 1920,
        "height": 1080,
        "fps": 30,
        "durationFrames": 180,
        "background": "#112233",
        "seed": 819,
        "assets": [{
            "id": "logo",
            "fileId": file_id.to_string(),
            "hash": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
            "mime": "image/gif",
            "bytes": 1,
            "width": 1,
            "height": 1
        }],
        "scenes": [
            {
                "id": "reveal",
                "name": "Reveal",
                "startFrame": 0,
                "durationFrames": 90,
                "layers": [{
                    "id": "logo-layer",
                    "type": "image",
                    "name": "Logo",
                    "z": 1,
                    "inFrame": 0,
                    "outFrameExclusive": 90,
                    "box": [160, 160, 640, 640],
                    "asset": "logo"
                }]
            },
            {
                "id": "second",
                "name": "Second",
                "startFrame": 90,
                "durationFrames": 90,
                "layers": [{
                    "id": "end-shape",
                    "type": "shape",
                    "name": "End",
                    "z": 1,
                    "inFrame": 0,
                    "outFrameExclusive": 90,
                    "box": [900, 400, 200, 200],
                    "shape": "ellipse",
                    "fill": "#ff8a00"
                }]
            }
        ]
    })
    .to_string()
}

#[tokio::test]
async fn motion_asset_handle_resolves_derives_media_and_revoke_fails_closed() -> TestResult<()> {
    const NAME: &str = "motion_asset_handle_resolves_derives_media_and_revoke_fails_closed";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(app) = App::new("assets-motion-handle").await? else {
        return Ok(());
    };
    let env = &app.env;
    let token = &env.owner_token;
    let chat = app.create_chat("Asset film chat").await?;
    let attachment = upload_png(&app.app, token, false).await?;

    // First turn binds the upload to the chat and queues normalization.
    app.stub().enqueue("saved")?;
    app.post_message(
        chat,
        json!({"content": "Use this logo", "attachmentIds": [attachment]}),
    )
    .await?;
    let asset_id = {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        let asset_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM assets WHERE tenant_id = $1 AND source_kind = 'chat_attachment' \
               AND source_id = $2 AND source_revision = 1",
        )
        .bind(env.tenant.as_uuid())
        .bind(attachment)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        asset_id
    };
    drain_asset_jobs(env, env.tenant).await?;
    let (rendition_sha, render_w, render_h, render_bytes): (String, i32, i32, i64) = {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        let row = sqlx::query_as(
            "SELECT sha256, width, height, byte_size FROM asset_renditions \
             WHERE tenant_id = $1 AND asset_id = $2 AND variant = 'canonical' \
             ORDER BY normalization_revision DESC, id DESC LIMIT 1",
        )
        .bind(env.tenant.as_uuid())
        .bind(asset_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };

    // New model storyboard output names the turn handle; the server resolves it to the asset id.
    app.stub().enqueue(&motion_artifact("asset:a1"))?;
    let turn = app
        .post_message(
            chat,
            json!({
                "content": "Make a short launch film with this logo.",
                "prismIntent": {"create": {"kind": "motion"}}
            }),
        )
        .await?;
    assert!(turn.contains("event: done"), "{turn}");
    let page = json_expect(
        &app.app,
        Method::GET,
        &format!("/v1/chats/{chat}/motion/storyboards"),
        token,
        None,
        StatusCode::OK,
    )
    .await?;
    let storyboard = page
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .cloned()
        .ok_or("storyboard was not saved")?;
    let storyboard_id = id(&storyboard)?;
    assert_eq!(
        storyboard.pointer("/shots/0/assetRefs/0"),
        Some(&json!(asset_id)),
        "handle must resolve to the shared asset id: {storyboard}"
    );

    // The build model tries to supply wrong metadata; the server derives it from the rendition.
    app.stub().enqueue(&scene_for_asset(asset_id))?;
    let draft = app.request_draft(chat, storyboard_id).await?;
    assert_eq!(draft.get("state").and_then(Value::as_str), Some("building"));
    let ready = app.wait_storyboard(chat, storyboard_id).await?;
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    let prism_id: Uuid =
        serde_json::from_value(ready.get("prismId").cloned().ok_or("missing prism id")?)?;
    let version: i32 =
        serde_json::from_value(ready.get("version").cloned().ok_or("missing version")?)?;
    let detail = json_expect(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism_id}"),
        token,
        None,
        StatusCode::OK,
    )
    .await?;
    let body = detail
        .get("versions")
        .and_then(Value::as_array)
        .and_then(|versions| {
            versions
                .iter()
                .find(|v| v.get("version").and_then(Value::as_i64) == Some(i64::from(version)))
        })
        .and_then(|v| v.get("bodyContent"))
        .and_then(Value::as_str)
        .ok_or("missing saved motion version")?;
    let scene: Value = serde_json::from_str(body)?;
    assert_eq!(
        scene.pointer("/assets/0/fileId").and_then(Value::as_str),
        Some(asset_id.to_string().as_str()),
        "{scene}"
    );
    assert_eq!(
        scene.pointer("/assets/0/hash").and_then(Value::as_str),
        Some(format!("sha256:{rendition_sha}").as_str()),
        "server must derive the rendition hash: {scene}"
    );
    assert_eq!(
        scene.pointer("/assets/0/mime").and_then(Value::as_str),
        Some("image/png"),
        "{scene}"
    );
    assert_eq!(
        scene.pointer("/assets/0/bytes").and_then(Value::as_i64),
        Some(render_bytes),
        "{scene}"
    );
    assert_eq!(
        scene.pointer("/assets/0/width").and_then(Value::as_i64),
        Some(i64::from(render_w)),
        "{scene}"
    );
    assert_eq!(
        scene.pointer("/assets/0/height").and_then(Value::as_i64),
        Some(i64::from(render_h)),
        "{scene}"
    );

    // Proof and delivery use the same pinned rendition while the asset is live.
    let still = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism_id}/versions/{version}/motion/stills/logo"),
        token,
        None,
    )
    .await?;
    assert_eq!(still.status(), StatusCode::OK);
    let poster = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism_id}/versions/{version}/motion/poster"),
        token,
        None,
    )
    .await?;
    assert_eq!(poster.status(), StatusCode::OK);
    let pins = json_expect(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism_id}/versions/{version}/assets"),
        token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert!(
        pins.get("data")
            .and_then(Value::as_array)
            .is_some_and(|rows| !rows.is_empty()),
        "motion version should pin its asset rendition: {pins}"
    );

    // Invite delivery shares the same live check.
    let invite = json_expect(
        &app.app,
        Method::POST,
        &format!("/v1/prisms/{prism_id}/grants"),
        token,
        Some(json!({
            "principalKind": "user",
            "email": "guest@example.test",
            "accessLevel": "view",
            "version": version
        })),
        StatusCode::OK,
    )
    .await?;
    let invite_token = invite
        .get("inviteUrl")
        .and_then(Value::as_str)
        .and_then(|url| url.rsplit("/s/invite/").next())
        .ok_or("missing invite token")?
        .to_owned();
    let invite_still = call(
        &app.app,
        Method::GET,
        &format!("/s/invite/{invite_token}/motion/stills/logo"),
        "",
        None,
    )
    .await?;
    assert_eq!(invite_still.status(), StatusCode::OK, "invite={invite}");

    // Revoking the source blocks every Motion delivery path immediately.
    let challenge = call(
        &app.app,
        Method::POST,
        &format!("/v1/assets/{asset_id}/revoke"),
        token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(challenge.status(), StatusCode::CONFLICT);
    let challenge_body: Value = body_json(challenge).await?;
    let confirm = challenge_body
        .pointer("/error/details/confirmToken")
        .and_then(Value::as_str)
        .ok_or("missing confirm token")?
        .to_owned();
    let revoked = call(
        &app.app,
        Method::POST,
        &format!("/v1/assets/{asset_id}/revoke"),
        token,
        Some(json!({"confirmToken": confirm})),
    )
    .await?;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    for path in [
        format!("/v1/prisms/{prism_id}/versions/{version}/motion/stills/logo"),
        format!("/v1/prisms/{prism_id}/versions/{version}/motion/poster"),
        format!("/v1/prisms/{prism_id}/versions/{version}/motion/frames/0"),
        format!("/s/invite/{invite_token}/motion/stills/logo"),
        format!("/s/invite/{invite_token}/motion/poster"),
    ] {
        let res = call(&app.app, Method::GET, &path, token, None).await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
    }

    // A later build using the revoked asset fails closed and creates no version.
    app.stub().enqueue(&motion_artifact("asset:a1"))?;
    let failed_turn = app
        .post_message(
            chat,
            json!({
                "content": "Make another film with this logo.",
                "prismIntent": {"create": {"kind": "motion"}}
            }),
        )
        .await?;
    assert!(failed_turn.contains("event: done"), "{failed_turn}");
    let storyboards = json_expect(
        &app.app,
        Method::GET,
        &format!("/v1/chats/{chat}/motion/storyboards"),
        token,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        storyboards
            .get("data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1),
        "revoked handle must not save a new storyboard"
    );
    Ok(())
}

fn motion_artifact_empty() -> String {
    let storyboard = json!({
        "title": "Empty film",
        "shots": [{
            "id": "reveal",
            "copy": "Bright by nature.",
            "durationFrames": 90,
            "assetRefs": [],
            "notes": "none"
        }],
        "audio": {"choice": "none", "fileId": null, "title": null, "license": null},
        "assumptions": ["no asset"]
    });
    format!(
        "<rantai-artifact id=\"empty-film\" kind=\"motion\" title=\"Empty film\">{storyboard}</rantai-artifact>"
    )
}

#[tokio::test]
async fn motion_storyboard_refuses_another_users_shared_asset() -> TestResult<()> {
    if !enter_motion_enabled_test().await? {
        return Ok(());
    }
    let Some(app) = App::new("assets-motion-foreign").await? else {
        return Ok(());
    };
    let env = &app.env;
    let token = &env.owner_token;
    let chat = app.create_chat("Foreign asset storyboard").await?;
    app.stub().enqueue(&motion_artifact_empty())?;
    let _ = app
        .post_message(
            chat,
            json!({
                "content": "Make a short film.",
                "prismIntent": {"create": {"kind": "motion"}}
            }),
        )
        .await?;
    let page = json_expect(
        &app.app,
        Method::GET,
        &format!("/v1/chats/{chat}/motion/storyboards"),
        token,
        None,
        StatusCode::OK,
    )
    .await?;
    let storyboard = page
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .cloned()
        .ok_or("storyboard was not saved")?;
    let storyboard_id = id(&storyboard)?;
    let foreign_asset = Uuid::now_v7();
    {
        let mut tx = env.pool.begin_tenant(env.tenant, Some(env.owner)).await?;
        sqlx::query(
            "INSERT INTO assets \
               (id, tenant_id, created_by_user_id, origin_kind, source_kind, source_id, \
                source_sha256, source_mime, source_byte_size, label, role, status) \
             VALUES ($1, $2, $3, 'chat', 'chat_attachment', $4, $5, 'image/png', 4, \
                     'Peer image', 'other', 'ready')",
        )
        .bind(foreign_asset)
        .bind(env.tenant.as_uuid())
        .bind(env.peer.as_uuid())
        .bind(Uuid::now_v7())
        .bind("0".repeat(64))
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO asset_renditions \
               (id, tenant_id, asset_id, variant, normalization_revision, mime, width, height, \
                byte_size, sha256, object_key) \
             VALUES ($1, $2, $3, 'canonical', 1, 'image/png', 1, 1, 4, $4, 'private/peer.png')",
        )
        .bind(Uuid::now_v7())
        .bind(env.tenant.as_uuid())
        .bind(foreign_asset)
        .bind("0".repeat(64))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let mut shots = storyboard
        .get("shots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(first) = shots.first_mut().and_then(Value::as_object_mut) {
        first.insert("assetRefs".to_owned(), json!([foreign_asset]));
    }
    let body = json!({
        "expectedRevision": 1,
        "title": "Empty film",
        "shots": shots,
        "audio": {"choice": "none", "fileId": null, "title": null, "license": null},
        "assumptions": ["no asset"]
    });
    let res = call(
        &app.app,
        Method::PUT,
        &format!("/v1/chats/{chat}/motion/storyboards/{storyboard_id}"),
        token,
        Some(body),
    )
    .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let refused: Value = body_json(res).await?;
    assert_eq!(
        refused
            .pointer("/error/errors/0/field")
            .and_then(Value::as_str),
        Some("/shots/0/assetRefs/0"),
        "{refused}"
    );
    assert_eq!(
        refused
            .pointer("/error/errors/0/code")
            .and_then(Value::as_str),
        Some("not_found"),
        "{refused}"
    );
    Ok(())
}

#[tokio::test]
async fn motion_catalog_icon_becomes_deterministic_raster_still() -> TestResult<()> {
    const NAME: &str = "motion_catalog_icon_becomes_deterministic_raster_still";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(app) = App::new("assets-motion-icon").await? else {
        return Ok(());
    };
    let token = &app.env.owner_token;
    let chat = app.create_chat("Icon film chat").await?;
    app.stub().enqueue(&motion_artifact("icon:lucide/search"))?;
    let turn = app
        .post_message(
            chat,
            json!({
                "content": "Make a short launch film with a search icon.",
                "prismIntent": {"create": {"kind": "motion"}}
            }),
        )
        .await?;
    assert!(turn.contains("event: done"), "{turn}");
    let page = json_expect(
        &app.app,
        Method::GET,
        &format!("/v1/chats/{chat}/motion/storyboards"),
        token,
        None,
        StatusCode::OK,
    )
    .await?;
    let storyboard = page
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .cloned()
        .ok_or("icon storyboard was not saved")?;
    let icon_asset = storyboard
        .pointer("/shots/0/assetRefs/0")
        .and_then(Value::as_str)
        .and_then(|raw| Uuid::parse_str(raw).ok())
        .ok_or("icon ref did not resolve to an asset id")?;
    let (source_kind, sha, width, height, kind): (String, String, i32, i32, String) = {
        let mut tx = app
            .env
            .pool
            .begin_tenant(app.env.tenant, Some(app.env.owner))
            .await?;
        let row = sqlx::query_as(
            "SELECT a.source_kind, r.sha256, r.width, r.height, r.mime \
             FROM assets a JOIN asset_renditions r \
               ON r.tenant_id = a.tenant_id AND r.asset_id = a.id \
              AND r.variant = 'canonical' \
             WHERE a.tenant_id = $1 AND a.id = $2",
        )
        .bind(app.env.tenant.as_uuid())
        .bind(icon_asset)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    assert_eq!(source_kind, "catalog_icon");
    assert_eq!(kind, "image/png");
    assert_eq!((width, height), (96, 96));
    assert_eq!(sha.len(), 64);

    app.stub().enqueue(&scene_for_asset(icon_asset))?;
    let storyboard_id = id(&storyboard)?;
    let _ = app.request_draft(chat, storyboard_id).await?;
    let ready = app.wait_storyboard(chat, storyboard_id).await?;
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    let prism_id: Uuid =
        serde_json::from_value(ready.get("prismId").cloned().ok_or("missing prism id")?)?;
    let detail = json_expect(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism_id}"),
        token,
        None,
        StatusCode::OK,
    )
    .await?;
    let body = detail
        .pointer("/versions/0/bodyContent")
        .and_then(Value::as_str)
        .ok_or("missing motion body")?;
    let scene: Value = serde_json::from_str(body)?;
    assert_eq!(
        scene.pointer("/assets/0/width").and_then(Value::as_i64),
        Some(96)
    );
    assert_eq!(
        scene.pointer("/assets/0/hash").and_then(Value::as_str),
        Some(format!("sha256:{sha}").as_str())
    );
    Ok(())
}
