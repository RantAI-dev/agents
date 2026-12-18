//! Shared fixture and stub-model helpers for Motion proposal acceptance and race suites.

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::routes_prisms_billing::dto::PrismCommentDto;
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

pub(crate) type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn sse_text(text: &str) -> String {
    let chunk = json!({"choices": [{"delta": {"content": text}}]});
    let usage = json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 5}});
    format!("data: {chunk}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
}

pub(crate) struct Stub {
    base_url: String,
    replies: Arc<Mutex<VecDeque<(String, u64)>>>,
    captured: Arc<Mutex<Vec<String>>>,
}

impl Stub {
    pub(crate) async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let replies: Arc<Mutex<VecDeque<(String, u64)>>> = Arc::new(Mutex::new(VecDeque::new()));
        let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let (r, c) = (Arc::clone(&replies), Arc::clone(&captured));
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let (r, c) = (Arc::clone(&r), Arc::clone(&c));
                tokio::spawn(async move {
                    let Some(body) = super::common::read_http_body(&mut stream).await else {
                        return;
                    };
                    if body.contains("\"response_format\"") {
                        let frame = sse_text(
                            &json!({
                                "standaloneQuery": "standalone",
                                "route": {"candidates": [], "switch": false},
                                "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
                            })
                            .to_string(),
                        );
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            frame.len(),
                            frame
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                        let _ = stream.flush().await;
                        return;
                    }
                    let (frame, delay_ms) = r
                        .lock()
                        .ok()
                        .and_then(|mut queue| queue.pop_front())
                        .unwrap_or_else(|| (sse_text("{}"), 0));
                    if let Ok(mut seen) = c.lock() {
                        seen.push(body);
                    }
                    if delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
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
            captured,
        })
    }

    pub(crate) fn base_url(&self) -> &str {
        &self.base_url
    }

    pub(crate) fn llm_config(&self) -> agents_worker::motion::ProposalLlmConfig {
        agents_worker::motion::ProposalLlmConfig {
            base_url: Some(Arc::from(self.base_url.as_str())),
            api_key: None,
            deadlines: agents_llm::deadlines::StreamDeadlines::default(),
        }
    }

    pub(crate) fn enqueue(&self, reply: &str) -> TestResult<()> {
        self.enqueue_delayed(reply, 0)
    }

    pub(crate) fn enqueue_delayed(&self, reply: &str, delay_ms: u64) -> TestResult<()> {
        self.enqueue_stream(sse_text(reply), delay_ms)
    }

    pub(crate) fn enqueue_stream(&self, frame: String, delay_ms: u64) -> TestResult<()> {
        let mut queue = self.replies.lock().map_err(|_| "reply queue lock")?;
        queue.push_back((frame, delay_ms));
        Ok(())
    }

    pub(crate) fn clear_replies(&self) -> TestResult<()> {
        let mut queue = self.replies.lock().map_err(|_| "reply queue lock")?;
        queue.clear();
        Ok(())
    }

    pub(crate) fn bodies(&self) -> Vec<String> {
        self.captured
            .lock()
            .map_or_else(|_| Vec::new(), |seen| seen.clone())
    }

    pub(crate) fn body(&self, index: usize) -> String {
        self.bodies().get(index).cloned().unwrap_or_default()
    }

    pub(crate) fn user_content(&self, index: usize) -> String {
        let body = self.body(index);
        let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        value
            .get("messages")
            .and_then(Value::as_array)
            .and_then(|messages| messages.last())
            .and_then(|last| last.get("content"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    pub(crate) async fn wait_captured(&self, want: usize) -> TestResult<()> {
        for _ in 0..500 {
            if self.bodies().len() >= want {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err(format!(
            "model was called {} times, wanted {want}",
            self.bodies().len()
        )
        .into())
    }
}

pub(crate) fn scene_multi() -> Value {
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 180, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [
            {
                "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
                "layers": [
                    {
                        "id": "headline", "type": "text", "name": "Headline", "z": 1,
                        "inFrame": 0, "outFrameExclusive": 90, "box": [120, 320, 1040, 240],
                        "text": "Bright by nature.",
                        "style": {"font": "brand-sans", "size": 108, "weight": 800, "fill": "#952311"}
                    },
                    {
                        "id": "can", "type": "shape", "name": "Can", "z": 2,
                        "inFrame": 0, "outFrameExclusive": 90, "box": [1300, 200, 400, 600],
                        "shape": "rect", "fill": "#ff8a00"
                    },
                    {
                        "id": "slice", "type": "shape", "name": "Slice", "z": 3,
                        "inFrame": 0, "outFrameExclusive": 90, "box": [700, 400, 200, 200],
                        "shape": "ellipse", "fill": "#ffb347",
                        "keys": {"rotation": [
                            {"frame": 0, "value": 0, "ease": "linear"},
                            {"frame": 89, "value": 180, "ease": "hold"}
                        ]}
                    }
                ]
            },
            {
                "id": "second", "name": "Second", "startFrame": 90, "durationFrames": 90,
                "layers": [
                    {
                        "id": "endcard", "type": "shape", "name": "End card", "z": 1,
                        "inFrame": 0, "outFrameExclusive": 90, "box": [900, 500, 120, 120],
                        "shape": "ellipse", "fill": "#ff8a00"
                    }
                ]
            }
        ]
    })
}

pub(crate) fn motion_reply(operations: Vec<Value>, outcomes: Vec<(Uuid, &str, &str)>) -> String {
    let outcomes: Vec<Value> = outcomes
        .into_iter()
        .map(|(root_id, result, summary)| {
            json!({ "rootId": root_id, "result": result, "summary": summary })
        })
        .collect();
    json!({ "operations": operations, "outcomes": outcomes }).to_string()
}

pub(crate) fn layer_anchor(
    scene_id: &str,
    layer_id: &str,
    start_frame: i64,
    end_frame_exclusive: i64,
    reference_frame: i64,
    stage: [f64; 2],
    scene_start: i64,
) -> Value {
    json!({
        "schema": 1,
        "sceneId": scene_id,
        "startFrame": start_frame,
        "endFrameExclusive": end_frame_exclusive,
        "referenceFrame": reference_frame,
        "sceneOffsetFrames": reference_frame - scene_start,
        "fps": 30,
        "target": {
            "type": "layer",
            "layerId": layer_id,
            "local": [0.5, 0.5],
            "stage": stage
        }
    })
}

pub(crate) fn can_anchor() -> Value {
    layer_anchor(
        "reveal",
        "can",
        72,
        73,
        72,
        [1500.0 / 1920.0, 500.0 / 1080.0],
        0,
    )
}

pub(crate) fn headline_anchor() -> Value {
    layer_anchor(
        "reveal",
        "headline",
        24,
        25,
        24,
        [640.0 / 1920.0, 440.0 / 1080.0],
        0,
    )
}

pub(crate) fn second_anchor() -> Value {
    layer_anchor(
        "second",
        "endcard",
        120,
        121,
        120,
        [960.0 / 1920.0, 560.0 / 1080.0],
        90,
    )
}

pub(crate) fn comment_body(anchor: &Value, body: &str) -> Value {
    json!({
        "version": 1,
        "anchorKind": "motion",
        "anchor": anchor,
        "body": body
    })
}

pub(crate) struct Fx {
    pub(crate) pool: DbPool,
    pub(crate) app: Router,
    pub(crate) tenant_a: TenantId,
    pub(crate) owner: UserId,
    pub(crate) viewer: UserId,
    pub(crate) other: UserId,
    pub(crate) owner_email: String,
    pub(crate) tok_owner: String,
    pub(crate) tok_viewer: String,
    pub(crate) tok_other: String,
    pub(crate) tok_outsider: String,
    pub(crate) stub: Stub,
}

impl Fx {
    pub(crate) async fn new() -> TestResult<Option<Self>> {
        if !super::common::enter_motion_enabled_test().await? {
            return Ok(None);
        }
        let Some((migrator_url, app_url)) = super::common::pg_urls() else {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
            );
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(&app_url, 20).await?;
        let tenant_a = TenantId::new();
        let tenant_b = TenantId::new();
        let owner = UserId::new();
        let viewer = UserId::new();
        let other = UserId::new();
        let outsider = UserId::new();
        let owner_email = format!("owner-{}@motion-proposals.local", owner.as_uuid().simple());
        sqlx::query(
            "INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Proposals A'), ($3, $4, 'Proposals B')",
        )
        .bind(tenant_a.as_uuid())
        .bind(format!("proposals-a-{}", tenant_a.as_uuid().simple()))
        .bind(tenant_b.as_uuid())
        .bind(format!("proposals-b-{}", tenant_b.as_uuid().simple()))
        .execute(migrator.raw_pool())
        .await?;
        for (user, label, email) in [
            (owner, "Owner A", owner_email.clone()),
            (
                viewer,
                "Viewer A",
                format!(
                    "viewer-{}@motion-proposals.local",
                    viewer.as_uuid().simple()
                ),
            ),
            (
                other,
                "Editor A",
                format!("editor-{}@motion-proposals.local", other.as_uuid().simple()),
            ),
            (
                outsider,
                "Outsider B",
                format!(
                    "outsider-{}@motion-proposals.local",
                    outsider.as_uuid().simple()
                ),
            ),
        ] {
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
                .bind(user.as_uuid())
                .bind(&email)
                .bind(label)
                .execute(migrator.raw_pool())
                .await?;
        }
        for (tenant, user, role, name, perms) in [
            (tenant_a, owner, "admin", "Admin", "ARRAY['*']"),
            (tenant_a, other, "editor", "Editor", "ARRAY['*']"),
            (tenant_a, viewer, "member", "Member", "ARRAY['prism.view']"),
            (tenant_b, outsider, "admin", "Admin", "ARRAY['*']"),
        ] {
            let mut tx = migrator.begin_tenant(tenant, Some(user)).await?;
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
                 VALUES ($1, $2, $3, $4, 'active')",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(user.as_uuid())
            .bind(role)
            .execute(tx.conn())
            .await?;
            let role_id = Uuid::now_v7();
            let sql = format!(
                "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
                 VALUES ($1, $2, $3, $4, {perms})"
            );
            sqlx::query(&sql)
                .bind(role_id)
                .bind(tenant.as_uuid())
                .bind(role)
                .bind(name)
                .execute(tx.conn())
                .await?;
            sqlx::query(
                "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(user.as_uuid())
            .bind(role_id)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let tok_owner =
            SessionService::issue_bearer_session(&pool, tenant_a, owner, ClientKind::Mobile, "o")
                .await?
                .access_token;
        let tok_viewer =
            SessionService::issue_bearer_session(&pool, tenant_a, viewer, ClientKind::Mobile, "v")
                .await?
                .access_token;
        let tok_other =
            SessionService::issue_bearer_session(&pool, tenant_a, other, ClientKind::Mobile, "e")
                .await?
                .access_token;
        let tok_outsider = SessionService::issue_bearer_session(
            &pool,
            tenant_b,
            outsider,
            ClientKind::Mobile,
            "x",
        )
        .await?
        .access_token;
        let stub = Stub::spawn().await?;
        let state = AppState {
            db: Some(pool.clone()),
            llm_base_url: Some(Arc::from(stub.base_url.as_str())),
            llm_default_model: Arc::from("stub-model"),
            ..AppState::default()
        };
        let (app, _) = build_router_and_openapi(state);
        Ok(Some(Self {
            pool,
            app,
            tenant_a,
            owner,
            viewer,
            other,
            owner_email,
            tok_owner,
            tok_viewer,
            tok_other,
            tok_outsider,
            stub,
        }))
    }

    pub(crate) async fn call(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
        idem: Option<&str>,
    ) -> TestResult<(StatusCode, Value)> {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if let Some(key) = idem {
            builder = builder.header("Idempotency-Key", key);
        }
        let bytes = body
            .map(|value| serde_json::to_vec(&value))
            .transpose()?
            .unwrap_or_default();
        let response = self
            .app
            .clone()
            .oneshot(builder.body(Body::from(bytes))?)
            .await?;
        let status = response.status();
        let bytes = response.into_body().collect().await?.to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, value))
    }

    pub(crate) async fn create_chat(&self, title: &str) -> TestResult<Uuid> {
        let (status, value) = self
            .call(
                Method::POST,
                "/v1/chats",
                Some(&self.tok_owner),
                Some(json!({ "title": title })),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        Ok(serde_json::from_value(
            value.get("id").cloned().ok_or("chat id")?,
        )?)
    }

    pub(crate) async fn post_chat_message_text(
        &self,
        chat_id: Uuid,
        body: Value,
    ) -> TestResult<(StatusCode, String)> {
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!("/v1/chats/{chat_id}/messages"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {}", self.tok_owner))
            .body(Body::from(serde_json::to_vec(&body)?))?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = response.into_body().collect().await?.to_bytes();
        Ok((status, String::from_utf8(bytes.to_vec())?))
    }

    pub(crate) async fn create_motion_prism(&self, scene: &Value) -> TestResult<Uuid> {
        let (status, value) = self
            .call(
                Method::POST,
                "/v1/prisms",
                Some(&self.tok_owner),
                Some(json!({
                    "kind": "motion",
                    "title": "Motion Proposals",
                    "entryFile": "motion.json",
                    "bodyContent": scene.to_string(),
                    "files": [],
                })),
                Some(&format!("proposals-create-{}", Uuid::now_v7())),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(serde_json::from_value(
            value.get("id").cloned().unwrap_or(Value::Null),
        )?)
    }

    pub(crate) async fn add_root(
        &self,
        prism_id: Uuid,
        anchor: &Value,
        body: &str,
    ) -> TestResult<PrismCommentDto> {
        let key = format!("root-{}", Uuid::now_v7());
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/comments"),
                Some(&self.tok_owner),
                Some(comment_body(anchor, body)),
                Some(&key),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        Ok(serde_json::from_value(value)?)
    }

    pub(crate) async fn create_ready_proposal(
        &self,
        prism_id: Uuid,
        refs: Vec<Value>,
        extra: Value,
    ) -> TestResult<Value> {
        let mut body = json!({
            "expectedBaseVersion": 1,
            "threads": refs,
        });
        if let (Some(map), Some(extra_map)) = (body.as_object_mut(), extra.as_object()) {
            for (key, value) in extra_map {
                map.insert(key.clone(), value.clone());
            }
        }
        let key = format!("proposal-{}", Uuid::now_v7());
        let (status, created) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/motion/proposals"),
                Some(&self.tok_owner),
                Some(body),
                Some(&key),
            )
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        let proposal_id: Uuid =
            serde_json::from_value(created.get("id").cloned().unwrap_or(Value::Null))?;
        self.wait_ready_proposal(prism_id, proposal_id).await
    }

    pub(crate) async fn wait_ready_proposal(
        &self,
        prism_id: Uuid,
        proposal_id: Uuid,
    ) -> TestResult<Value> {
        let mut last = Value::Null;
        for _ in 0..300 {
            let (status, value) = self
                .call(
                    Method::GET,
                    &format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}"),
                    Some(&self.tok_owner),
                    None,
                    None,
                )
                .await?;
            assert_eq!(status, StatusCode::OK, "{value}");
            let state = value
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if state == "validating"
                && let (Some(digest), Some(candidate_body)) = (
                    value.get("candidateDigest").and_then(Value::as_str),
                    value.get("candidateBody").and_then(Value::as_str),
                )
            {
                self.seed_proposal_proof(prism_id, proposal_id, digest, candidate_body)
                    .await?;
                let (status, promoted) = self
                    .call(
                        Method::GET,
                        &format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}"),
                        Some(&self.tok_owner),
                        None,
                        None,
                    )
                    .await?;
                assert_eq!(status, StatusCode::OK, "{promoted}");
                return Ok(promoted);
            }
            if !matches!(state, "queued" | "generating" | "validating") {
                return Ok(value);
            }
            last = value;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err(format!("proposal never settled: {last}").into())
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "test seed mirrors the proposal claim columns under test"
    )]
    pub(crate) async fn seed_proposal_from_thread(
        &self,
        prism_id: Uuid,
        root: &PrismCommentDto,
        state: &str,
        attempts: i32,
        claimed_at: Option<chrono::DateTime<chrono::Utc>>,
        updated_at: chrono::DateTime<chrono::Utc>,
    ) -> TestResult<Uuid> {
        let proposal_id = Uuid::now_v7();
        let placement = root
            .placements
            .iter()
            .find(|placement| placement.version == root.version)
            .or_else(|| root.placements.first())
            .ok_or("missing placement")?;
        let mut tx = self
            .pool
            .begin_tenant(self.tenant_a, Some(self.owner))
            .await?;
        let replies: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM prism_comments \
             WHERE tenant_id = $1 AND prism_id = $2 AND parent_id = $3 \
             ORDER BY created_at ASC, id ASC",
        )
        .bind(self.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(root.id)
        .fetch_all(tx.conn())
        .await?;
        let selected = json!([{
            "rootId": root.id,
            "threadRevision": root.revision,
            "placementRevision": placement.placement_revision,
            "mappingState": placement.mapping_state,
            "anchor": placement.anchor,
            "note": root.body,
            "replies": replies
        }]);
        sqlx::query(
            "INSERT INTO prism_motion_proposals \
               (id, tenant_id, prism_id, base_version, owner_user_id, state, scope, \
                allow_duration_change, allow_asset_replacement, allow_reparenting, \
                selected_threads_json, context_json, model, attempts, claimed_at, \
                expires_at, created_at, updated_at) \
             VALUES ($1, $2, $3, 1, $4, $5, 'target_in_scene', false, false, false, \
                     $6, '{}'::jsonb, 'stub-model', $7, $8, \
                     now() + INTERVAL '24 hours', $9, $9)",
        )
        .bind(proposal_id)
        .bind(self.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(self.owner.as_uuid())
        .bind(state)
        .bind(&selected)
        .bind(attempts)
        .bind(claimed_at)
        .bind(updated_at)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_motion_proposal_roots \
               (tenant_id, prism_id, proposal_id, root_id, base_version, \
                thread_revision, placement_revision) \
             VALUES ($1, $2, $3, $4, 1, $5, $6)",
        )
        .bind(self.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(proposal_id)
        .bind(root.id)
        .bind(root.revision)
        .bind(placement.placement_revision)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(proposal_id)
    }

    pub(crate) async fn seed_proposal_proof(
        &self,
        prism_id: Uuid,
        proposal_id: Uuid,
        digest: &str,
        candidate_body: &str,
    ) -> TestResult<()> {
        let scene = agents_prism::validate_scene(
            candidate_body.as_bytes(),
            agents_prism::ValidateOptions { max_schema: 2 },
        )?;
        let mut tx = self
            .pool
            .begin_tenant(self.tenant_a, Some(self.owner))
            .await?;
        sqlx::query(
            "INSERT INTO prism_motion_proposal_artifacts \
               (tenant_id, prism_id, proposal_id, state, source_sha256, engine_fingerprint, \
                attempts, updated_at) \
             VALUES ($1, $2, $3, 'ready', $4, $5, 1, now()) \
             ON CONFLICT (tenant_id, prism_id, proposal_id) DO UPDATE SET \
               state = 'ready', source_sha256 = EXCLUDED.source_sha256, \
               engine_fingerprint = EXCLUDED.engine_fingerprint, error_code = NULL, \
               claimed_at = NULL, updated_at = now()",
        )
        .bind(self.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(proposal_id)
        .bind(digest)
        .bind(agents_motion::ENGINE_FINGERPRINT)
        .execute(tx.conn())
        .await?;
        for asset in &scene.assets {
            sqlx::query(
                "INSERT INTO prism_motion_proposal_stills \
                   (tenant_id, prism_id, proposal_id, asset_id, source_sha256, sha256, width, \
                    height, byte_size, updated_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 1, now()) \
                 ON CONFLICT (tenant_id, prism_id, proposal_id, asset_id) DO UPDATE SET \
                   source_sha256 = EXCLUDED.source_sha256, updated_at = now()",
            )
            .bind(self.tenant_a.as_uuid())
            .bind(prism_id)
            .bind(proposal_id)
            .bind(&asset.id)
            .bind(&asset.hash)
            .bind(format!("{:064x}", 0x55u64))
            .bind(i64::from(asset.width))
            .bind(i64::from(asset.height))
            .execute(tx.conn())
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    #[allow(dead_code, reason = "shared test helper for proposal tests")]
    pub(crate) async fn wait_proposal(
        &self,
        prism_id: Uuid,
        proposal_id: Uuid,
    ) -> TestResult<Value> {
        let mut last = Value::Null;
        for _ in 0..200 {
            let (status, value) = self
                .call(
                    Method::GET,
                    &format!("/v1/prisms/{prism_id}/motion/proposals/{proposal_id}"),
                    Some(&self.tok_owner),
                    None,
                    None,
                )
                .await?;
            assert_eq!(status, StatusCode::OK, "{value}");
            let state = value
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !matches!(state, "queued" | "generating" | "validating") {
                return Ok(value);
            }
            last = value;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err(format!("proposal never settled: {last}").into())
    }

    pub(crate) async fn versions(&self, prism_id: Uuid) -> TestResult<Vec<(i32, String)>> {
        let (status, value) = self
            .call(
                Method::GET,
                &format!("/v1/prisms/{prism_id}"),
                Some(&self.tok_owner),
                None,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        let mut versions: Vec<(i32, String)> = value
            .get("versions")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let version = i32::try_from(item.get("version")?.as_i64()?).ok()?;
                        let body = item.get("bodyContent")?.as_str()?.to_owned();
                        Some((version, body))
                    })
                    .collect()
            })
            .unwrap_or_default();
        versions.sort_by_key(|(version, _)| *version);
        Ok(versions)
    }

    pub(crate) fn other_user_id(&self) -> Uuid {
        self.other.as_uuid()
    }

    pub(crate) async fn grant_access(
        &self,
        prism_id: Uuid,
        principal_id: Uuid,
        access_level: &str,
    ) -> TestResult<()> {
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/grants"),
                Some(&self.tok_owner),
                Some(json!({
                    "principalKind": "user",
                    "principalId": principal_id,
                    "accessLevel": access_level
                })),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(())
    }

    #[allow(dead_code, reason = "shared test helper for proposal tests")]
    pub(crate) async fn seed_attachment(&self, id: Uuid, sha256: &str) -> TestResult<()> {
        self.seed_attachment_meta(id, sha256, "image/png", 20480)
            .await
    }

    pub(crate) async fn seed_attachment_meta(
        &self,
        id: Uuid,
        sha256: &str,
        mime: &str,
        byte_size: i64,
    ) -> TestResult<()> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant_a, Some(self.owner))
            .await?;
        sqlx::query(
            "INSERT INTO chat_attachments \
               (id, tenant_id, user_id, filename, mime_type, kind, byte_size, sha256, \
                object_key, extracted_text, page_count, visual_page_keys, is_incognito) \
             VALUES ($1, $2, $3, 'source.png', $6, 'image', $7, $4, $5, '', 1, '[]', false) \
             ON CONFLICT (tenant_id, id) DO UPDATE SET sha256 = EXCLUDED.sha256, \
               byte_size = EXCLUDED.byte_size, mime_type = EXCLUDED.mime_type, \
               kind = EXCLUDED.kind, user_id = EXCLUDED.user_id, is_incognito = false",
        )
        .bind(id)
        .bind(self.tenant_a.as_uuid())
        .bind(self.owner.as_uuid())
        .bind(sha256)
        .bind(format!(
            "tenants/{}/files/{id}/source.png",
            self.tenant_a.as_uuid()
        ))
        .bind(mime)
        .bind(byte_size)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn seed_attachment_bytes(
        &self,
        id: Uuid,
        filename: &str,
        mime: &str,
        bytes: &[u8],
    ) -> TestResult<String> {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(bytes);
        let mut sha256 = String::with_capacity(64);
        for byte in digest {
            let _ = std::fmt::Write::write_fmt(&mut sha256, format_args!("{byte:02x}"));
        }
        let kind = if mime.starts_with("image/") {
            "image"
        } else if mime.starts_with("audio/") {
            "audio"
        } else {
            "document"
        };
        let object_key = format!("tenants/{}/files/{id}/upload", self.tenant_a.as_uuid());
        agents_storage::ObjectStore::default()
            .put(&object_key, bytes, mime)
            .await
            .map_err(|_| "store attachment bytes")?;
        let mut tx = self
            .pool
            .begin_tenant(self.tenant_a, Some(self.owner))
            .await?;
        let sql = format!(
            "INSERT INTO chat_attachments \
               (id, tenant_id, user_id, filename, mime_type, kind, byte_size, sha256, \
                object_key, extracted_text, page_count, visual_page_keys, is_incognito) \
             VALUES ($1, $2, $3, $4, $5, '{kind}', $6, $7, $8, '', 1, '[]', false) \
             ON CONFLICT (tenant_id, id) DO UPDATE SET filename = EXCLUDED.filename, \
               mime_type = EXCLUDED.mime_type, kind = EXCLUDED.kind, \
               byte_size = EXCLUDED.byte_size, sha256 = EXCLUDED.sha256, \
               object_key = EXCLUDED.object_key, user_id = EXCLUDED.user_id, \
               is_incognito = false, expires_at = NULL"
        );
        sqlx::query(&sql)
            .bind(id)
            .bind(self.tenant_a.as_uuid())
            .bind(self.owner.as_uuid())
            .bind(filename)
            .bind(mime)
            .bind(i64::try_from(bytes.len()).unwrap_or(0))
            .bind(&sha256)
            .bind(&object_key)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
        Ok(sha256)
    }

    pub(crate) async fn invite_token(&self, prism_id: Uuid, email: &str) -> TestResult<String> {
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/grants"),
                Some(&self.tok_owner),
                Some(json!({
                    "principalKind": "user",
                    "email": email,
                    "accessLevel": "view",
                    "version": 1
                })),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        let url = value
            .get("inviteUrl")
            .and_then(Value::as_str)
            .ok_or("missing inviteUrl")?;
        Ok(url
            .rsplit("/s/invite/")
            .next()
            .filter(|token| !token.is_empty() && *token != url)
            .ok_or("missing invite token")?
            .to_owned())
    }
}

pub(crate) fn thread_ref(root: &PrismCommentDto) -> Value {
    let placement_revision = root
        .placements
        .iter()
        .find(|placement| placement.version == 1)
        .map_or(1, |placement| placement.placement_revision);
    json!({
        "rootId": root.id,
        "threadRevision": root.revision,
        "placementRevision": placement_revision,
    })
}

pub(crate) fn error_code(value: &Value) -> &str {
    value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or("")
}
