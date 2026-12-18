//! P0 asset vertical slice: turn handles, compact inventory, `search_assets`, HTML/React
//! resolution, offline embedding, plus tenancy/permission pairs for the new paths.
#![allow(
    clippy::indexing_slicing,
    reason = "integration tests read fixed JSON fixture pointers"
)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::common::*;
use crate::it_assets::{Env, TINY_PNG, confirm_token, drain_asset_jobs, setup};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::http::{Method, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use uuid::Uuid;

const OTHER_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEUlEQVR4nGPgEpH7D8IMMAYAJowE7aLIR4MAAAAASUVORK5CYII=";

type Responder = Box<dyn Fn(&str) -> String + Send>;

pub(crate) struct Stub {
    base_url: String,
    replies: Arc<Mutex<VecDeque<Responder>>>,
    captured: Arc<Mutex<Vec<String>>>,
}

pub(crate) fn sse_text(text: &str) -> String {
    let escaped = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_owned());
    let chunk = format!("{{\"choices\":[{{\"delta\":{{\"content\":{escaped}}}}}]}}");
    let usage = json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 5}});
    format!("data: {chunk}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
}

fn sse_tool_call(call_id: &str, name: &str, arguments: &Value) -> String {
    let args = arguments.to_string();
    let chunk = json!({
        "choices": [{
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "id": call_id,
                    "type": "function",
                    "function": { "name": name, "arguments": args }
                }]
            }
        }]
    });
    let done = json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]});
    let usage = json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 5}});
    format!("data: {chunk}\n\ndata: {done}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
}

impl Stub {
    pub(crate) async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let replies: Arc<Mutex<VecDeque<Responder>>> = Arc::new(Mutex::new(VecDeque::new()));
        let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let (r, c) = (Arc::clone(&replies), Arc::clone(&captured));
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let (r, c) = (Arc::clone(&r), Arc::clone(&c));
                tokio::spawn(async move {
                    let Some(body) = read_http_body(&mut stream).await else {
                        return;
                    };
                    if body.contains("\"response_format\"") {
                        let frame = json!({
                            "standaloneQuery": "standalone",
                            "route": {"candidates": [], "switch": false},
                            "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
                        })
                        .to_string();
                        let payload = sse_text(&frame);
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            payload.len(),
                            payload
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                        return;
                    }
                    // The detached automatic repair would otherwise race the next turn for a
                    // queued reply; refusing it keeps each queued reply bound to its turn.
                    if body.contains("You repair one Prism artifact") {
                        let _ = stream
                            .write_all(
                                b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                            )
                            .await;
                        return;
                    }
                    if let Ok(mut seen) = c.lock() {
                        seen.push(body.clone());
                    }
                    let responder = r.lock().ok().and_then(|mut queue| queue.pop_front());
                    let payload =
                        responder.map_or_else(|| sse_text("stub answer"), |reply| reply(&body));
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.flush().await;
                });
            }
        });
        Ok(Self {
            base_url: format!("http://{addr}"),
            replies,
            captured,
        })
    }

    pub(crate) fn enqueue_text(&self, text: &str) -> TestResult<()> {
        let text = text.to_owned();
        self.replies
            .lock()
            .map_err(|_| "reply queue lock")?
            .push_back(Box::new(move |_| sse_text(&text)));
        Ok(())
    }

    pub(crate) fn enqueue_dynamic(
        &self,
        responder: impl Fn(&str) -> String + Send + 'static,
    ) -> TestResult<()> {
        self.replies
            .lock()
            .map_err(|_| "reply queue lock")?
            .push_back(Box::new(responder));
        Ok(())
    }

    pub(crate) fn bodies(&self) -> Vec<String> {
        self.captured
            .lock()
            .map_or_else(|_| Vec::new(), |seen| seen.clone())
    }
}

pub(crate) struct App {
    pub(crate) env: Env,
    pub(crate) stub: Stub,
    pub(crate) app: Router,
}

impl App {
    pub(crate) async fn new(label: &str) -> TestResult<Option<Self>> {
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
        Ok(Some(Self { env, stub, app }))
    }

    pub(crate) async fn create_chat(&self, token: &str, title: &str) -> TestResult<Uuid> {
        let chat = json_expect(
            &self.app,
            Method::POST,
            "/v1/chats",
            token,
            Some(json!({"title": title})),
            StatusCode::CREATED,
        )
        .await?;
        id(&chat)
    }

    pub(crate) async fn upload(&self, token: &str, filename: &str) -> TestResult<Uuid> {
        self.upload_bytes(token, filename, TINY_PNG).await
    }

    pub(crate) async fn upload_bytes(
        &self,
        token: &str,
        filename: &str,
        bytes: &[u8],
    ) -> TestResult<Uuid> {
        let uploaded = json_expect(
            &self.app,
            Method::POST,
            "/v1/files",
            token,
            Some(json!({
                "filename": filename,
                "dataBase64": STANDARD.encode(bytes),
                "isIncognito": false,
            })),
            StatusCode::CREATED,
        )
        .await?;
        id(&uploaded)
    }

    pub(crate) async fn turn(&self, token: &str, chat: Uuid, body: Value) -> TestResult<String> {
        let res = call(
            &self.app,
            Method::POST,
            &format!("/v1/chats/{chat}/messages"),
            token,
            Some(body),
        )
        .await?;
        let status = res.status();
        let text = body_text(res).await?;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(text.contains("event: done"), "turn must finish: {text}");
        Ok(text)
    }

    pub(crate) async fn occurrence(&self, token: &str, chat: Uuid) -> TestResult<Value> {
        let reg = json_expect(
            &self.app,
            Method::GET,
            &format!("/v1/chats/{chat}/prisms"),
            token,
            None,
            StatusCode::OK,
        )
        .await?;
        reg.get("occurrences")
            .and_then(Value::as_array)
            .and_then(|rows| rows.first())
            .cloned()
            .ok_or_else(|| "missing occurrence".into())
    }

    pub(crate) async fn asset_id_for_attachment(&self, attachment: Uuid) -> TestResult<Uuid> {
        let mut tx = self
            .env
            .pool
            .begin_tenant(self.env.tenant, Some(self.env.owner))
            .await?;
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM assets WHERE tenant_id = $1 AND source_kind = 'chat_attachment' \
             AND source_id = $2 AND source_revision = 1",
        )
        .bind(self.env.tenant.as_uuid())
        .bind(attachment)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    pub(crate) async fn asset_id_for_project_file(&self, file_id: Uuid) -> TestResult<Uuid> {
        let mut tx = self
            .env
            .pool
            .begin_tenant(self.env.tenant, Some(self.env.owner))
            .await?;
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM assets WHERE tenant_id = $1 AND source_kind = 'project_file' \
             AND source_id = $2 AND source_revision = 1",
        )
        .bind(self.env.tenant.as_uuid())
        .bind(file_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    pub(crate) async fn canonical_base64(&self, asset_id: Uuid) -> TestResult<String> {
        let mut tx = self
            .env
            .pool
            .begin_tenant(self.env.tenant, Some(self.env.owner))
            .await?;
        let key: String = sqlx::query_scalar(
            "SELECT object_key FROM asset_renditions \
             WHERE tenant_id = $1 AND asset_id = $2 AND variant = 'canonical'",
        )
        .bind(self.env.tenant.as_uuid())
        .bind(asset_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        let bytes = self
            .env
            .store
            .get(&key)
            .await
            .map_err(|err| format!("storage read failed: {}", err.code.as_str()))?;
        Ok(STANDARD.encode(bytes))
    }

    pub(crate) async fn version_asset_pairs(
        &self,
        token: &str,
        prism: Uuid,
        version: i64,
    ) -> TestResult<Vec<(String, Option<Uuid>)>> {
        let page = json_expect(
            &self.app,
            Method::GET,
            &format!("/v1/prisms/{prism}/versions/{version}/assets"),
            token,
            None,
            StatusCode::OK,
        )
        .await?;
        Ok(page["data"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| {
                        let handle = row["handle"].as_str()?.to_owned();
                        let asset = row["assetId"]
                            .as_str()
                            .and_then(|raw| Uuid::parse_str(raw).ok());
                        Some((handle, asset))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    pub(crate) async fn version_asset_handles(
        &self,
        token: &str,
        prism: Uuid,
        version: i64,
    ) -> TestResult<Vec<String>> {
        let page = json_expect(
            &self.app,
            Method::GET,
            &format!("/v1/prisms/{prism}/versions/{version}/assets"),
            token,
            None,
            StatusCode::OK,
        )
        .await?;
        Ok(page["data"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| row["handle"].as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default())
    }

    pub(crate) async fn wait_validation(
        &self,
        token: &str,
        prism: Uuid,
        version: i64,
    ) -> TestResult<(String, Vec<String>)> {
        for _ in 0..100 {
            let detail = json_expect(
                &self.app,
                Method::GET,
                &format!("/v1/prisms/{prism}"),
                token,
                None,
                StatusCode::OK,
            )
            .await?;
            let row = detail["versions"].as_array().and_then(|versions| {
                versions
                    .iter()
                    .find(|v| v["version"].as_i64() == Some(version))
            });
            if let Some(row) = row {
                let status = row["validationStatus"].as_str().unwrap_or("").to_owned();
                if status == "invalid" || status == "ok" {
                    let diagnostics = row["validationDiagnostics"]
                        .as_array()
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    return Ok((status, diagnostics));
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        Err("validation never settled".into())
    }
}

pub(crate) fn system_prompt(body: &str) -> String {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    value
        .pointer("/messages/0/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// Opening of the injected inventory block; the prompt contract also names `<turn_assets>` in prose.
pub(crate) const INVENTORY_OPEN: &str = "<turn_assets untrusted=";

pub(crate) fn inventory_assets(body: &str) -> Vec<Value> {
    let prompt = system_prompt(body);
    let Some(start) = prompt.find(INVENTORY_OPEN) else {
        return Vec::new();
    };
    let Some(open_end) = prompt[start..].find('>').map(|at| start + at + 1) else {
        return Vec::new();
    };
    let Some(close) = prompt[open_end..]
        .find("</turn_assets>")
        .map(|at| open_end + at)
    else {
        return Vec::new();
    };
    let block = prompt.get(open_end..close).unwrap_or("");
    let Some(json_start) = block.find('{') else {
        return Vec::new();
    };
    let Some(json_end) = block.rfind('}') else {
        return Vec::new();
    };
    serde_json::from_str::<Value>(block.get(json_start..=json_end).unwrap_or("{}"))
        .ok()
        .and_then(|value| value.get("assets").and_then(Value::as_array).cloned())
        .unwrap_or_default()
}

pub(crate) fn handle_for_label(body: &str, label: &str) -> Option<String> {
    inventory_assets(body).into_iter().find_map(|item| {
        (item["label"].as_str() == Some(label))
            .then(|| item["handle"].as_str().map(ToOwned::to_owned))
            .flatten()
    })
}

pub(crate) fn tool_payload(body: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(body).ok()?;
    let messages = value.get("messages")?.as_array()?;
    let content = messages
        .iter()
        .rev()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("tool"))?
        .get("content")?
        .as_str()?;
    serde_json::from_str(content).ok()
}

pub(crate) fn artifact_tag(id: &str, kind: &str, title: &str, body: &str) -> String {
    format!(
        "<rantai-artifact id=\"{id}\" kind=\"{kind}\" title=\"{title}\">{body}</rantai-artifact>"
    )
}

#[tokio::test]
async fn a01_a09_later_turn_and_selection_reuse_embed_pixels_offline() -> TestResult<()> {
    let Some(app) = App::new("vslice-a01").await? else {
        return Ok(());
    };
    let owner = &app.env.owner_token;
    let chat = app.create_chat(owner, "Launch chat").await?;
    let logo_file = app.upload(owner, "Brand logo.png").await?;
    let shot_file = app.upload(owner, "HR dashboard.png").await?;

    app.stub.enqueue_text("saved")?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "Remember these two images",
            "attachmentIds": [logo_file, shot_file],
        }),
    )
    .await?;
    drain_asset_jobs(&app.env, app.env.tenant).await?;
    let logo_asset = app.asset_id_for_attachment(logo_file).await?;
    let shot_asset = app.asset_id_for_attachment(shot_file).await?;
    let logo_b64 = app.canonical_base64(logo_asset).await?;
    let shot_b64 = app.canonical_base64(shot_asset).await?;

    // Later turn without re-upload: inventory supplies handles; model places both.
    app.stub.enqueue_dynamic(|body| {
        let logo = handle_for_label(body, "Brand logo").unwrap_or_else(|| "asset:a1".to_owned());
        let shot = handle_for_label(body, "HR dashboard").unwrap_or_else(|| "asset:a2".to_owned());
        sse_text(&artifact_tag(
            "landing",
            "html",
            "Landing",
            &format!(
                "<section><header><img src=\"{logo}\" alt=\"Brand logo\"></header>\
                 <figure><img src=\"{shot}\" alt=\"HR dashboard\"></figure></section>"
            ),
        ))
    })?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "Make a landing page with the logo and HR screenshot",
            "prismIntent": {"create": {"kind": "html"}},
        }),
    )
    .await?;
    let bodies = app.stub.bodies();
    let second_body = bodies.get(1).ok_or("missing model request")?;
    assert!(
        system_prompt(second_body).contains(INVENTORY_OPEN),
        "compact asset inventory must be injected"
    );
    assert!(
        !system_prompt(second_body).contains(&app.env.tenant.as_uuid().to_string()),
        "prompt must not leak storage keys or tenant ids"
    );
    let occ = app.occurrence(owner, chat).await?;
    let prism = Uuid::parse_str(occ["prismId"].as_str().ok_or("prism id")?)?;
    let version = occ["version"].as_i64().ok_or("version")?;
    let handles = app.version_asset_handles(owner, prism, version).await?;
    assert_eq!(handles.len(), 2, "{handles:?}");

    // Offline/standalone render: real canonical bytes, no handles or API URLs.
    let res = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let csp = res
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(csp.contains("connect-src 'none'"), "{csp}");
    let html = body_text(res).await?;
    assert!(html.contains(&logo_b64), "logo canonical bytes missing");
    assert!(
        html.contains(&shot_b64),
        "screenshot canonical bytes missing"
    );
    assert!(!html.contains("src=\"asset:a"), "{html}");
    assert!(!html.contains("/v1/files/") && !html.contains("/v1/assets/"));
    assert!(!html.contains("tenants/"));

    // A fresh unrelated chat has no inventory and fails to place the old handle.
    let fresh = app.create_chat(owner, "Fresh chat").await?;
    app.stub.enqueue_text("nothing attached")?;
    app.turn(owner, fresh, json!({"content": "hello"})).await?;
    let fresh_bodies = app.stub.bodies();
    let fresh_body = fresh_bodies.last().ok_or("fresh body")?;
    assert!(!system_prompt(fresh_body).contains(INVENTORY_OPEN));
    assert!(handle_for_label(fresh_body, "Brand logo").is_none());

    // Explicit selection via project scope in a fresh chat (owner positive control).
    let project = json_expect(
        &app.app,
        Method::POST,
        "/v1/projects",
        owner,
        Some(json!({"name": "Launch project"})),
        StatusCode::CREATED,
    )
    .await?;
    let project_id = id(&project)?;
    let project_file = json_expect(
        &app.app,
        Method::POST,
        &format!("/v1/projects/{project_id}/files"),
        owner,
        Some(json!({
            "filename": "Project logo.png",
            "dataBase64": STANDARD.encode(TINY_PNG),
        })),
        StatusCode::CREATED,
    )
    .await?;
    let project_file_id = id(&project_file)?;
    drain_asset_jobs(&app.env, app.env.tenant).await?;
    let project_asset = app.asset_id_for_project_file(project_file_id).await?;
    let project_b64 = app.canonical_base64(project_asset).await?;
    let project_chat = json_expect(
        &app.app,
        Method::POST,
        "/v1/chats",
        owner,
        Some(json!({"title": "Project chat", "projectId": project_id})),
        StatusCode::CREATED,
    )
    .await?;
    let project_chat_id = id(&project_chat)?;
    app.stub.enqueue_dynamic(|body| {
        let logo = handle_for_label(body, "Project logo").unwrap_or_else(|| "asset:a1".to_owned());
        sse_text(&artifact_tag(
            "fresh-page",
            "html",
            "Fresh",
            &format!("<img src=\"{logo}\" alt=\"Project logo\">"),
        ))
    })?;
    app.turn(
        owner,
        project_chat_id,
        json!({
            "content": "Use this selected logo",
            "prismIntent": {"create": {"kind": "html"}},
            "assetSelections": [{"assetId": project_asset, "use": "place"}],
        }),
    )
    .await?;
    let fresh = project_chat_id;
    let fresh_occ = app.occurrence(owner, fresh).await?;
    let fresh_prism = Uuid::parse_str(fresh_occ["prismId"].as_str().ok_or("fresh prism")?)?;
    let fresh_version = fresh_occ["version"].as_i64().ok_or("fresh version")?;
    let handles = app
        .version_asset_handles(owner, fresh_prism, fresh_version)
        .await?;
    assert_eq!(handles.len(), 1, "{handles:?}");
    let res = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{fresh_prism}/versions/{fresh_version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let html = body_text(res).await?;
    assert!(html.contains(&project_b64));
    Ok(())
}

#[tokio::test]
async fn a02_reference_only_is_never_pinned_or_rendered_until_reapproved() -> TestResult<()> {
    let Some(app) = App::new("vslice-a02").await? else {
        return Ok(());
    };
    let owner = &app.env.owner_token;
    let chat = app.create_chat(owner, "Reference only").await?;
    let file = app.upload(owner, "Layout inspiration.png").await?;
    app.stub.enqueue_text("ready")?;
    app.turn(
        owner,
        chat,
        json!({"content": "upload this image", "attachmentIds": [file]}),
    )
    .await?;
    drain_asset_jobs(&app.env, app.env.tenant).await?;
    let asset_id = app.asset_id_for_attachment(file).await?;
    let b64 = app.canonical_base64(asset_id).await?;
    app.stub.enqueue_text("reference only")?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "Keep this as visual reference only",
            "assetSelections": [{"assetId": asset_id, "use": "reference_only"}],
        }),
    )
    .await?;

    // Model output tries to place the reference-only handle.
    app.stub.enqueue_dynamic(|body| {
        let handle = inventory_assets(body)
            .first()
            .and_then(|item| item["handle"].as_str().map(ToOwned::to_owned))
            .unwrap_or_else(|| "asset:a1".to_owned());
        sse_text(&artifact_tag(
            "bad-placement",
            "html",
            "Bad",
            &format!("<img src=\"{handle}\" alt=\"inspiration\">"),
        ))
    })?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "Use the inspiration picture in a page",
            "prismIntent": {"create": {"kind": "html"}},
        }),
    )
    .await?;
    let occ = app.occurrence(owner, chat).await?;
    let prism = Uuid::parse_str(occ["prismId"].as_str().ok_or("prism id")?)?;
    let version = occ["version"].as_i64().ok_or("version")?;
    let handles = app.version_asset_handles(owner, prism, version).await?;
    assert!(
        handles.is_empty(),
        "reference-only must not pin: {handles:?}"
    );
    let res = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let (status, diagnostics) = app.wait_validation(owner, prism, version).await?;
    assert_eq!(status, "invalid", "{diagnostics:?}");
    assert!(
        diagnostics
            .iter()
            .any(|line| line.contains("reference-only") || line.contains("asset:a")),
        "{diagnostics:?}"
    );

    // Explicit user reapproval switches the chat choice to place and succeeds.
    app.stub.enqueue_dynamic(|body| {
        let handle = inventory_assets(body)
            .first()
            .and_then(|item| item["handle"].as_str().map(ToOwned::to_owned))
            .unwrap_or_else(|| "asset:a1".to_owned());
        sse_text(&artifact_tag(
            "approved-placement",
            "html",
            "Approved",
            &format!("<img src=\"{handle}\" alt=\"inspiration\">"),
        ))
    })?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "Use it for real now",
            "prismIntent": {"create": {"kind": "html"}},
            "assetSelections": [{"assetId": asset_id, "use": "place"}],
        }),
    )
    .await?;
    let reg = json_expect(
        &app.app,
        Method::GET,
        &format!("/v1/chats/{chat}/prisms"),
        owner,
        None,
        StatusCode::OK,
    )
    .await?;
    let rows = reg["occurrences"].as_array().cloned().unwrap_or_default();
    let latest = rows.last().ok_or("approved occurrence")?;
    let prism2 = Uuid::parse_str(latest["prismId"].as_str().ok_or("prism2")?)?;
    let version2 = latest["version"].as_i64().ok_or("version2")?;
    let res = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism2}/versions/{version2}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let html = body_text(res).await?;
    assert!(html.contains(&b64));
    Ok(())
}

#[tokio::test]
async fn a03_search_assets_bounds_pages_and_excludes_other_actors() -> TestResult<()> {
    let Some(app) = App::new("vslice-a03").await? else {
        return Ok(());
    };
    let owner = &app.env.owner_token;
    let peer = &app.env.peer_token;
    let chat = app.create_chat(owner, "Search chat").await?;
    let peer_chat = app.create_chat(peer, "Peer chat").await?;

    let owner_logo = app.upload(owner, "logo primary.png").await?;
    let owner_alt = app.upload(owner, "logo alternate.png").await?;
    let peer_logo = app.upload(peer, "logo secret.png").await?;
    app.stub.enqueue_text("ok")?;
    app.turn(
        owner,
        chat,
        json!({"content": "my logos", "attachmentIds": [owner_logo, owner_alt]}),
    )
    .await?;
    app.turn(
        peer,
        peer_chat,
        json!({"content": "peer logo", "attachmentIds": [peer_logo]}),
    )
    .await?;
    drain_asset_jobs(&app.env, app.env.tenant).await?;

    // First page: owner's two logos visible, peer's never leaked.
    app.stub.enqueue_dynamic(|_| {
        sse_tool_call(
            "call-search-1",
            "search_assets",
            &json!({"query": "logo", "scope": "chat"}),
        )
    })?;
    app.stub.enqueue_text("done")?;
    app.turn(owner, chat, json!({"content": "find logos"}))
        .await?;
    let bodies = app.stub.bodies();
    let second = bodies.last().ok_or("tool request body")?;
    let payload = tool_payload(second).ok_or("tool result payload")?;
    let assets = payload["assets"].as_array().cloned().unwrap_or_default();
    assert!(!assets.is_empty() && assets.len() <= 12, "{payload}");
    assert!(
        assets
            .iter()
            .any(|item| item["label"] == json!("logo primary"))
    );
    assert!(
        assets
            .iter()
            .any(|item| item["label"] == json!("logo alternate"))
    );
    assert!(
        assets
            .iter()
            .all(|item| item["label"] != json!("logo secret"))
    );
    for item in &assets {
        let handle = item["handle"].as_str().unwrap_or("");
        assert!(handle.starts_with("asset:a"), "{handle}");
    }
    let tenant = app.env.tenant.as_uuid();
    let owner_asset = app.asset_id_for_attachment(owner_logo).await?;
    let mut tx = app
        .env
        .pool
        .begin_tenant(app.env.tenant, Some(app.env.owner))
        .await?;
    let mapped: Option<Uuid> = sqlx::query_scalar(
        "SELECT asset_id FROM turn_assets \
         WHERE tenant_id = $1 AND run_id = ( \
           SELECT id FROM chat_runs WHERE tenant_id = $1 AND session_id = $2 \
           ORDER BY created_at DESC LIMIT 1) \
           AND asset_id = $3 LIMIT 1",
    )
    .bind(tenant)
    .bind(chat)
    .bind(owner_asset)
    .fetch_optional(tx.conn())
    .await?;
    tx.commit().await?;
    assert!(mapped.is_some(), "search must persist assigned turn handle");

    // Catalog pagination: >24 candidates, <=12 per page, stable opaque cursor.
    let first_page: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    app.stub.enqueue_dynamic(move |_| {
        sse_tool_call(
            "call-page-1",
            "search_assets",
            &json!({"query": "a", "scope": "catalog"}),
        )
    })?;
    let fp2 = Arc::clone(&first_page);
    app.stub.enqueue_dynamic(move |body| {
        if let Some(payload) = tool_payload(body)
            && let Ok(mut slot) = fp2.lock()
        {
            *slot = Some(payload);
        }
        let cursor = tool_payload(body)
            .and_then(|p| p["nextCursor"].as_str().map(ToOwned::to_owned))
            .unwrap_or_default();
        sse_tool_call(
            "call-page-2",
            "search_assets",
            &json!({"query": "a", "scope": "catalog", "cursor": cursor}),
        )
    })?;
    let fp3 = Arc::clone(&first_page);
    app.stub.enqueue_dynamic(move |body| {
        if let Some(payload) = tool_payload(body)
            && let Ok(mut slot) = fp3.lock()
        {
            *slot = Some(payload);
        }
        sse_text("paged")
    })?;
    let catalog_chat = app.create_chat(owner, "Catalog chat").await?;
    app.turn(owner, catalog_chat, json!({"content": "find icons"}))
        .await?;
    let page2 = first_page
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .ok_or("missing second page payload")?;
    let items = page2["assets"].as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 12, "{page2}");
    assert!(
        page2["nextCursor"].as_str().is_some(),
        "more than 24 candidates remain"
    );
    let mut handles: Vec<String> = items
        .iter()
        .filter_map(|item| item["handle"].as_str().map(ToOwned::to_owned))
        .collect();
    handles.sort();
    handles.dedup();
    assert_eq!(handles.len(), 12);
    Ok(())
}

#[tokio::test]
async fn a08_html_and_jsx_ignore_literal_text_pin_used_handles_and_reject_unknown() -> TestResult<()>
{
    let Some(app) = App::new("vslice-a08").await? else {
        return Ok(());
    };
    let owner = &app.env.owner_token;
    let chat = app.create_chat(owner, "Fixtures").await?;
    let one = app.upload(owner, "One.png").await?;
    let two = app.upload(owner, "Two.png").await?;
    let three = app.upload(owner, "Three.png").await?;
    app.stub.enqueue_text("ready")?;
    app.turn(
        owner,
        chat,
        json!({"content": "hold these", "attachmentIds": [one, two, three]}),
    )
    .await?;
    drain_asset_jobs(&app.env, app.env.tenant).await?;
    let a1 = app.asset_id_for_attachment(one).await?;
    let a2 = app.asset_id_for_attachment(two).await?;
    let a3 = app.asset_id_for_attachment(three).await?;
    let a1_b64 = app.canonical_base64(a1).await?;
    let a2_b64 = app.canonical_base64(a2).await?;

    // Explicitly select all three; artifact uses a1 and a2 as placements, while a3 appears
    // only as literal text in code/comment/script strings.
    app.stub.enqueue_text(&artifact_tag(
        "html-fixture",
        "html",
        "HTML fixture",
        r##"<!doctype html><html><head><style>
          /* url("asset:a3") */
          .hero { background: url("asset:a2"); }
        </style></head><body>
          <p>asset:a3 is literal text</p>
          <code><img src="asset:a3"></code>
          <!-- <img src="asset:a3"> -->
          <script>const example = '<img src="asset:a3">'; const u = "url(asset:a3)";</script>
          <img src="asset:a1" alt="One">
        </body></html>"##,
    ))?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "make the html fixture",
            "prismIntent": {"create": {"kind": "html"}},
            "assetSelections": [
                {"assetId": a1, "use": "place"},
                {"assetId": a2, "use": "place"},
                {"assetId": a3, "use": "place"}
            ],
        }),
    )
    .await?;
    let occ = app.occurrence(owner, chat).await?;
    let prism = Uuid::parse_str(occ["prismId"].as_str().ok_or("prism")?)?;
    let version = occ["version"].as_i64().ok_or("version")?;
    let handles = app.version_asset_handles(owner, prism, version).await?;
    assert_eq!(handles, vec!["asset:a1", "asset:a2"], "{handles:?}");
    let res = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let html = body_text(res).await?;
    assert!(html.contains(&a1_b64) && html.contains(&a2_b64));
    assert!(html.contains("<p>asset:a3 is literal text</p>"));
    assert!(html.contains("<code><img src=\"asset:a3\"></code>"));
    let _ = a3;

    // Unknown handle: saved with only the valid used pin, then validation rejects it.
    app.stub.enqueue_text(&artifact_tag(
        "unknown-handle",
        "html",
        "Unknown",
        "<div><img src=\"asset:a1\" alt=\"One\"><img src=\"asset:a99\" alt=\"?\"></div>",
    ))?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "another page with a bad handle",
            "prismIntent": {"create": {"kind": "html"}},
        }),
    )
    .await?;
    let reg = json_expect(
        &app.app,
        Method::GET,
        &format!("/v1/chats/{chat}/prisms"),
        owner,
        None,
        StatusCode::OK,
    )
    .await?;
    let rows = reg["occurrences"].as_array().cloned().unwrap_or_default();
    let bad = rows.last().ok_or("bad occurrence")?;
    let bad_prism = Uuid::parse_str(bad["prismId"].as_str().ok_or("bad prism")?)?;
    let bad_version = bad["version"].as_i64().ok_or("bad version")?;
    let (status, diagnostics) = app.wait_validation(owner, bad_prism, bad_version).await?;
    assert_eq!(status, "invalid", "{diagnostics:?}");
    assert!(
        diagnostics.iter().any(|line| line.contains("asset:a99")),
        "{diagnostics:?}"
    );
    let bad_handles = app
        .version_asset_handles(owner, bad_prism, bad_version)
        .await?;
    assert_eq!(bad_handles, vec!["asset:a1"], "{bad_handles:?}");

    // JSX fixture: literal handle text in comments/code strings stays text; named Lucide
    // import from allowlist resolves, unknown import and dynamic handle are invalid.
    let jsx_chat = app.create_chat(owner, "JSX").await?;
    let jsx_file = app.upload(owner, "JsxShot.png").await?;
    app.stub.enqueue_text("stored")?;
    app.turn(
        owner,
        jsx_chat,
        json!({"content": "store screenshot", "attachmentIds": [jsx_file]}),
    )
    .await?;
    drain_asset_jobs(&app.env, app.env.tenant).await?;
    app.stub.enqueue_dynamic(|body| {
        let handle = inventory_assets(body)
            .first()
            .and_then(|item| item["handle"].as_str().map(ToOwned::to_owned))
            .unwrap_or_else(|| "asset:a1".to_owned());
        let tsx = format!(
            "import {{ Search }} from \"lucide-react\";\n\
             // <img src=\"{handle}\" /> asset:a1\n\
             const example = \"<img src='{handle}'>\";\n\
             export default function App() {{\n\
               return <div><p>asset:a1 stays text</p><Search size={{16}} />\
               <img src=\"{handle}\" alt=\"Shot\" /></div>;\n\
             }}"
        );
        sse_text(&artifact_tag("jsx-page", "react", "JSX fixture", &tsx))
    })?;
    app.turn(
        owner,
        jsx_chat,
        json!({
            "content": "make react page",
            "prismIntent": {"create": {"kind": "react"}},
        }),
    )
    .await?;
    let jsx_occ = app.occurrence(owner, jsx_chat).await?;
    let jsx_prism = Uuid::parse_str(jsx_occ["prismId"].as_str().ok_or("jsx prism")?)?;
    let jsx_version = jsx_occ["version"].as_i64().ok_or("jsx version")?;
    let jsx_handles = app
        .version_asset_handles(owner, jsx_prism, jsx_version)
        .await?;
    assert!(
        jsx_handles.contains(&"asset:a1".to_owned())
            && jsx_handles.contains(&"icon:lucide/search".to_owned()),
        "{jsx_handles:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a11_cross_tenant_other_user_incognito_denied_with_owner_controls() -> TestResult<()> {
    let Some(app) = App::new("vslice-a11").await? else {
        return Ok(());
    };
    let owner = &app.env.owner_token;
    let peer = &app.env.peer_token;
    let outsider = &app.env.outsider_token;
    let chat = app.create_chat(owner, "Private assets").await?;
    let file = app.upload(owner, "Private logo.png").await?;
    app.stub.enqueue_text("saved")?;
    app.turn(
        owner,
        chat,
        json!({"content": "private upload", "attachmentIds": [file]}),
    )
    .await?;
    drain_asset_jobs(&app.env, app.env.tenant).await?;
    let asset_id = app.asset_id_for_attachment(file).await?;

    // Positive controls: owner thumbnail + selection + render work.
    let owner_thumb = call(
        &app.app,
        Method::GET,
        &format!("/v1/assets/{asset_id}/thumbnail"),
        owner,
        None,
    )
    .await?;
    assert_eq!(owner_thumb.status(), StatusCode::OK);
    app.stub.enqueue_dynamic(|body| {
        let handle = inventory_assets(body)
            .first()
            .and_then(|item| item["handle"].as_str().map(ToOwned::to_owned))
            .unwrap_or_else(|| "asset:a1".to_owned());
        sse_text(&artifact_tag(
            "private-page",
            "html",
            "Private",
            &format!("<img src=\"{handle}\" alt=\"Private\">"),
        ))
    })?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "make private page",
            "prismIntent": {"create": {"kind": "html"}},
        }),
    )
    .await?;
    let occ = app.occurrence(owner, chat).await?;
    let prism = Uuid::parse_str(occ["prismId"].as_str().ok_or("prism")?)?;
    let version = occ["version"].as_i64().ok_or("version")?;
    let owner_render = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(owner_render.status(), StatusCode::OK);

    // Reader denials: other same-tenant user, cross-tenant user, owner wrong chat selection.
    for denied in [peer.as_str(), outsider.as_str()] {
        let thumb = call(
            &app.app,
            Method::GET,
            &format!("/v1/assets/{asset_id}/thumbnail"),
            denied,
            None,
        )
        .await?;
        assert_eq!(thumb.status(), StatusCode::NOT_FOUND);
        let render = call(
            &app.app,
            Method::GET,
            &format!("/v1/prisms/{prism}/versions/{version}/render"),
            denied,
            None,
        )
        .await?;
        assert_eq!(render.status(), StatusCode::NOT_FOUND);
    }
    let peer_chat = app.create_chat(peer, "Peer").await?;
    let denied_selection = call(
        &app.app,
        Method::POST,
        &format!("/v1/chats/{peer_chat}/messages"),
        peer,
        Some(json!({
            "content": "steal",
            "assetSelections": [{"assetId": asset_id, "use": "place"}],
        })),
    )
    .await?;
    assert_eq!(denied_selection.status(), StatusCode::NOT_FOUND);
    let outsider_chat = app.create_chat(outsider, "Outsider").await?;
    let denied_cross = call(
        &app.app,
        Method::POST,
        &format!("/v1/chats/{outsider_chat}/messages"),
        outsider,
        Some(json!({
            "content": "cross tenant",
            "assetSelections": [{"assetId": asset_id, "use": "place"}],
        })),
    )
    .await?;
    assert_eq!(denied_cross.status(), StatusCode::NOT_FOUND);
    let denied_owner_chat = call(
        &app.app,
        Method::POST,
        &format!("/v1/chats/{chat}/messages"),
        peer,
        Some(json!({"content": "wrong owner"})),
    )
    .await?;
    assert_eq!(denied_owner_chat.status(), StatusCode::NOT_FOUND);

    // Peer search tool path: own turn inventory/tool never sees owner's asset.
    app.stub.enqueue_dynamic(|_| {
        sse_tool_call(
            "peer-search",
            "search_assets",
            &json!({"query": "Private", "scope": "all"}),
        )
    })?;
    app.stub.enqueue_text("peer done")?;
    app.turn(peer, peer_chat, json!({"content": "search"}))
        .await?;
    let peer_bodies = app.stub.bodies();
    let peer_tool_body = peer_bodies.last().ok_or("peer tool body")?;
    assert!(handle_for_label(peer_tool_body, "Private logo").is_none());
    let peer_result = tool_payload(peer_tool_body).ok_or("peer tool result")?;
    assert!(
        !peer_result.to_string().contains("Private logo"),
        "{peer_result}"
    );

    // Revocation after a warmed render cache still denies the next render/download.
    let approval = call(
        &app.app,
        Method::POST,
        &format!("/v1/assets/{asset_id}/revoke"),
        owner,
        Some(json!({})),
    )
    .await?;
    assert_eq!(approval.status(), StatusCode::CONFLICT);
    let approval_body: Value = body_json(approval).await?;
    let token = confirm_token(&approval_body)?;
    let revoked = call(
        &app.app,
        Method::POST,
        &format!("/v1/assets/{asset_id}/revoke"),
        owner,
        Some(json!({"confirmToken": token})),
    )
    .await?;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    let after_revoke = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(after_revoke.status(), StatusCode::NOT_FOUND);

    // Incognito: selection rejected, no handle inventory/tool exposed, no durable asset.
    let incognito = json_expect(
        &app.app,
        Method::POST,
        "/v1/chats",
        owner,
        Some(json!({"title": "Incognito", "isIncognito": true})),
        StatusCode::CREATED,
    )
    .await?;
    let incognito_chat = id(&incognito)?;
    let incognito_file = app.upload(owner, "Incognito.png").await?;
    let denied_incognito = call(
        &app.app,
        Method::POST,
        &format!("/v1/chats/{incognito_chat}/messages"),
        owner,
        Some(json!({
            "content": "private",
            "attachmentIds": [incognito_file],
            "assetSelections": [{"assetId": asset_id, "use": "place"}],
        })),
    )
    .await?;
    assert_eq!(denied_incognito.status(), StatusCode::BAD_REQUEST);
    app.stub.enqueue_text("incognito answer")?;
    app.turn(
        owner,
        incognito_chat,
        json!({"content": "just chat privately", "attachmentIds": [incognito_file]}),
    )
    .await?;
    let incognito_body = app.stub.bodies();
    let last_incognito = incognito_body.last().ok_or("incognito body")?;
    assert!(!system_prompt(last_incognito).contains(INVENTORY_OPEN));
    let req: Value = serde_json::from_str(last_incognito).unwrap_or(Value::Null);
    let has_search_tool = req["tools"]
        .as_array()
        .map(|tools| {
            tools.iter().any(|tool| {
                tool.pointer("/function/name").and_then(Value::as_str) == Some("search_assets")
            })
        })
        .unwrap_or(false);
    assert!(!has_search_tool);
    let mut tx = app
        .env
        .pool
        .begin_tenant(app.env.tenant, Some(app.env.owner))
        .await?;
    let incog_assets: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM assets WHERE tenant_id = $1 AND source_kind = 'chat_attachment' \
         AND source_id = $2",
    )
    .bind(app.env.tenant.as_uuid())
    .bind(incognito_file)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(incog_assets, 0);
    let _ = &app.env.owner;
    Ok(())
}

#[tokio::test]
async fn edits_seed_base_pin_numbers_and_assign_new_handles_monotonically() -> TestResult<()> {
    let Some(app) = App::new("vslice-edit").await? else {
        return Ok(());
    };
    let owner = &app.env.owner_token;
    let chat = app.create_chat(owner, "Edit handles").await?;
    let first_file = app.upload(owner, "Edit one.png").await?;
    let second_file = app.upload(owner, "Edit two.png").await?;
    app.stub.enqueue_text("stored")?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "store both",
            "attachmentIds": [first_file, second_file],
        }),
    )
    .await?;
    drain_asset_jobs(&app.env, app.env.tenant).await?;
    let first_asset = app.asset_id_for_attachment(first_file).await?;
    let second_asset = app.asset_id_for_attachment(second_file).await?;

    // v1 uses only the first image.
    app.stub.enqueue_dynamic(|body| {
        let one = handle_for_label(body, "Edit one").unwrap_or_else(|| "asset:a1".to_owned());
        sse_text(&artifact_tag(
            "edit-page",
            "html",
            "Edit page",
            &format!("<img src=\"{one}\" alt=\"Edit one\">"),
        ))
    })?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "make the first version",
            "prismIntent": {"create": {"kind": "html"}},
        }),
    )
    .await?;
    let occ = app.occurrence(owner, chat).await?;
    let prism = Uuid::parse_str(occ["prismId"].as_str().ok_or("prism")?)?;
    let v1 = occ["version"].as_i64().ok_or("v1")?;
    let v1_pairs = app.version_asset_pairs(owner, prism, v1).await?;
    assert_eq!(v1_pairs.len(), 1, "{v1_pairs:?}");
    let (base_handle, base_asset) = v1_pairs.first().ok_or("v1 pin")?.clone();
    assert_eq!(base_asset, Some(first_asset));
    let base_number: u32 = base_handle
        .strip_prefix("asset:a")
        .and_then(|raw| raw.parse().ok())
        .ok_or("base handle number")?;

    // Edit: base pin keeps its exact handle; explicit selection of a different asset gets a
    // monotonically higher handle and never rebinds the base handle.
    app.stub.enqueue_dynamic(|body| {
        let one = handle_for_label(body, "Edit one").unwrap_or_default();
        let two = handle_for_label(body, "Edit two").unwrap_or_default();
        sse_text(&artifact_tag(
            "edit-page",
            "html",
            "Edit page",
            &format!("<img src=\"{one}\" alt=\"Edit one\"><img src=\"{two}\" alt=\"Edit two\">"),
        ))
    })?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "add the second image",
            "prismIntent": {"edit": {"prismId": prism, "version": v1}},
            "assetSelections": [{"assetId": second_asset, "use": "place"}],
        }),
    )
    .await?;
    let reg = json_expect(
        &app.app,
        Method::GET,
        &format!("/v1/chats/{chat}/prisms"),
        owner,
        None,
        StatusCode::OK,
    )
    .await?;
    let occ2 = reg["occurrences"]
        .as_array()
        .and_then(|rows| rows.last())
        .cloned()
        .ok_or("latest occurrence")?;
    let v2 = occ2["version"].as_i64().ok_or("v2")?;
    assert!(v2 > v1, "{occ2}");
    let v2_pairs = app.version_asset_pairs(owner, prism, v2).await?;
    assert_eq!(v2_pairs.len(), 2, "{v2_pairs:?}");
    assert!(
        v2_pairs
            .iter()
            .any(|(handle, asset)| handle == &base_handle && *asset == Some(first_asset)),
        "{v2_pairs:?}"
    );
    let new_handle = v2_pairs
        .iter()
        .find(|(_, asset)| *asset == Some(second_asset))
        .map(|(handle, _)| handle.clone())
        .ok_or("new asset pin")?;
    let new_number: u32 = new_handle
        .strip_prefix("asset:a")
        .and_then(|raw| raw.parse().ok())
        .ok_or("new handle number")?;
    assert!(new_number > base_number, "{new_handle} <= {base_handle}");
    Ok(())
}

#[tokio::test]
async fn a12_public_share_and_invite_embed_pinned_assets_and_isolate_tenants() -> TestResult<()> {
    let Some(app) = App::new("vslice-a12").await? else {
        return Ok(());
    };
    let owner = &app.env.owner_token;
    let chat = app.create_chat(owner, "Share assets").await?;
    let logo_file = app.upload(owner, "Share logo.png").await?;
    app.stub.enqueue_text("saved")?;
    app.turn(
        owner,
        chat,
        json!({"content": "remember the logo", "attachmentIds": [logo_file]}),
    )
    .await?;
    drain_asset_jobs(&app.env, app.env.tenant).await?;
    let logo_asset = app.asset_id_for_attachment(logo_file).await?;
    let logo_b64 = app.canonical_base64(logo_asset).await?;

    app.stub.enqueue_dynamic(|body| {
        let handle = handle_for_label(body, "Share logo").unwrap_or_else(|| "asset:a1".to_owned());
        sse_text(&artifact_tag(
            "share-page",
            "html",
            "Shared page",
            &format!("<img src=\"{handle}\" alt=\"Share logo\">"),
        ))
    })?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "make a page with the logo",
            "prismIntent": {"create": {"kind": "html"}},
        }),
    )
    .await?;
    let occ = app.occurrence(owner, chat).await?;
    let prism = Uuid::parse_str(occ["prismId"].as_str().ok_or("prism")?)?;
    let version = occ["version"].as_i64().ok_or("version")?;

    // Owner positive control: the authenticated preview embeds the canonical bytes.
    let owner_render = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(owner_render.status(), StatusCode::OK);
    assert!(body_text(owner_render).await?.contains(&logo_b64));

    // Public share embeds the pinned image bytes without a session or raw handles.
    let link = json_expect(
        &app.app,
        Method::POST,
        &format!("/v1/prisms/{prism}/public-links"),
        owner,
        Some(json!({"version": version})),
        StatusCode::OK,
    )
    .await?;
    let share_token = link["token"].as_str().ok_or("share token")?.to_owned();
    let share = call_optional(
        &app.app,
        Method::GET,
        &format!("/s/{share_token}"),
        None,
        None,
    )
    .await?;
    assert_eq!(share.status(), StatusCode::OK);
    let share_html = body_text(share).await?;
    assert!(
        share_html.contains(&logo_b64),
        "share must embed image bytes"
    );
    assert!(!share_html.contains("asset:a"), "share leaked a raw handle");
    assert!(share_html.contains("img-src data: blob:"));

    // Email invite viewer resolves the same pins for the invited version.
    let grant = json_expect(
        &app.app,
        Method::POST,
        &format!("/v1/prisms/{prism}/grants"),
        owner,
        Some(json!({
            "principalKind": "user",
            "email": "guest@example.com",
            "accessLevel": "view",
            "version": version,
        })),
        StatusCode::OK,
    )
    .await?;
    let invite_url = grant["inviteUrl"].as_str().ok_or("invite url")?;
    let invite_token = invite_url
        .rsplit("/s/invite/")
        .next()
        .filter(|token| !token.is_empty())
        .ok_or("invite token")?;
    let invite = call_optional(
        &app.app,
        Method::GET,
        &format!("/s/invite/{invite_token}"),
        None,
        None,
    )
    .await?;
    assert_eq!(invite.status(), StatusCode::OK);
    let invite_html = body_text(invite).await?;
    assert!(
        invite_html.contains(&logo_b64),
        "invite must embed image bytes"
    );
    assert!(
        !invite_html.contains("asset:a"),
        "invite leaked a raw handle"
    );

    // Another tenant's share renders only that tenant's pinned asset.
    let outsider = &app.env.outsider_token;
    let other_bytes = STANDARD.decode(OTHER_PNG_B64)?;
    let other_chat = app.create_chat(outsider, "Other tenant").await?;
    let other_file = app
        .upload_bytes(outsider, "Other logo.png", &other_bytes)
        .await?;
    app.stub.enqueue_text("saved")?;
    app.turn(
        outsider,
        other_chat,
        json!({"content": "remember this", "attachmentIds": [other_file]}),
    )
    .await?;
    drain_asset_jobs(&app.env, app.env.outsider_tenant).await?;
    let other_asset: Uuid = {
        let mut tx = app
            .env
            .pool
            .begin_tenant(app.env.outsider_tenant, None)
            .await?;
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM assets WHERE tenant_id = $1 AND source_kind = 'chat_attachment' \
             AND source_id = $2 AND source_revision = 1",
        )
        .bind(app.env.outsider_tenant.as_uuid())
        .bind(other_file)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        id
    };
    let other_key: String = {
        let mut tx = app
            .env
            .pool
            .begin_tenant(app.env.outsider_tenant, None)
            .await?;
        let key: String = sqlx::query_scalar(
            "SELECT object_key FROM asset_renditions \
             WHERE tenant_id = $1 AND asset_id = $2 AND variant = 'canonical'",
        )
        .bind(app.env.outsider_tenant.as_uuid())
        .bind(other_asset)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        key
    };
    let other_b64 = STANDARD.encode(
        app.env
            .store
            .get(&other_key)
            .await
            .map_err(|err| format!("other storage read: {}", err.code.as_str()))?,
    );
    app.stub.enqueue_dynamic(|body| {
        let handle = handle_for_label(body, "Other logo").unwrap_or_else(|| "asset:a1".to_owned());
        sse_text(&artifact_tag(
            "other-page",
            "html",
            "Other page",
            &format!("<img src=\"{handle}\" alt=\"Other logo\">"),
        ))
    })?;
    app.turn(
        outsider,
        other_chat,
        json!({
            "content": "make other page",
            "prismIntent": {"create": {"kind": "html"}},
        }),
    )
    .await?;
    let other_occ = app.occurrence(outsider, other_chat).await?;
    let other_prism = Uuid::parse_str(other_occ["prismId"].as_str().ok_or("other prism")?)?;
    let other_version = other_occ["version"].as_i64().ok_or("other version")?;
    let other_link = json_expect(
        &app.app,
        Method::POST,
        &format!("/v1/prisms/{other_prism}/public-links"),
        outsider,
        Some(json!({"version": other_version})),
        StatusCode::OK,
    )
    .await?;
    let other_token = other_link["token"].as_str().ok_or("other share token")?;
    let other_share = call_optional(
        &app.app,
        Method::GET,
        &format!("/s/{other_token}"),
        None,
        None,
    )
    .await?;
    assert_eq!(other_share.status(), StatusCode::OK);
    let other_html = body_text(other_share).await?;
    assert!(other_html.contains(&other_b64));
    assert!(
        !other_html.contains(&logo_b64),
        "another tenant's share must not embed this tenant's asset"
    );
    let _ = (other_prism, other_version);

    // Revoking the asset fails closed on the share and invite, with no bytes or handle.
    let challenge = call(
        &app.app,
        Method::POST,
        &format!("/v1/assets/{logo_asset}/revoke"),
        owner,
        Some(json!({})),
    )
    .await?;
    assert_eq!(challenge.status(), StatusCode::CONFLICT);
    let challenge_body: Value = body_json(challenge).await?;
    let token = confirm_token(&challenge_body)?;
    let revoked = call(
        &app.app,
        Method::POST,
        &format!("/v1/assets/{logo_asset}/revoke"),
        owner,
        Some(json!({"confirmToken": token})),
    )
    .await?;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    let after = call_optional(
        &app.app,
        Method::GET,
        &format!("/s/{share_token}"),
        None,
        None,
    )
    .await?;
    assert_eq!(after.status(), StatusCode::NOT_FOUND);
    let after_html = body_text(after).await?;
    assert!(!after_html.contains(&logo_b64));
    assert!(!after_html.contains("asset:a"));
    let after_invite = call_optional(
        &app.app,
        Method::GET,
        &format!("/s/invite/{invite_token}"),
        None,
        None,
    )
    .await?;
    assert_eq!(after_invite.status(), StatusCode::NOT_FOUND);

    // The other tenant's share is unaffected by this tenant's revocation.
    let other_again = call_optional(
        &app.app,
        Method::GET,
        &format!("/s/{other_token}"),
        None,
        None,
    )
    .await?;
    assert_eq!(other_again.status(), StatusCode::OK);
    assert!(body_text(other_again).await?.contains(&other_b64));
    let _ = std::fs::remove_dir_all(&app.env.storage_dir);
    Ok(())
}
