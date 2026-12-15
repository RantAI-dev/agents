//! Integration tests for Tencent CubeSandbox (E2B-compatible KVM microVM) client:
//! - Ephemeral microVM create/exec/destroy + strict fail-closed mode
//! - Session-scoped microVM reuse + native `lifecycle: { onTimeout: "pause", autoResume: true }`
//! - Explicit pause (`POST /sandboxes/{id}/pause`) + transparent resume (`POST /sandboxes/{id}/connect`)
//! - 503 `Retry-After` lifecycle-transition retry & 404 server-side eviction recovery
//! - Multi-tenant & multi-user isolation for identical `session_id` values
//! - Concurrent same-session calls serialized without double-spawning (N concurrent -> 1 create)
//! - Bounded LRU session cap (`max_sessions`) and explicit `reset_session` / `destroy_session`

use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

use agents_kernel::{TenantId, UserId};
use agents_sandbox::{
    CodeLanguage, CubeSandboxClient, CubeSandboxConfig, DockerSandboxExecutor, SandboxBackendMode,
    SandboxExecError, SandboxRuntimeConfig, SandboxSessionScope,
};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use tokio::net::TcpListener;

struct StubCube {
    files: Mutex<HashMap<String, Vec<u8>>>,
    create_bodies: Mutex<Vec<Value>>,
    paused_ids: Mutex<Vec<String>>,
    deleted_ids: Mutex<Vec<String>>,
    /// Per-sandbox state: `"running"` or `"paused"`. Absent means deleted/evicted.
    states: Mutex<HashMap<String, String>>,
    created: AtomicUsize,
    connected: AtomicUsize,
    paused: AtomicUsize,
    deleted: AtomicUsize,
    fail_create: bool,
    transient_503_once: AtomicBool,
    /// Overrides the shell listing response as `(exit_code, stdout)`.
    listing_override: Mutex<Option<(i32, String)>>,
}

fn connect_bytes(messages: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for msg in messages {
        if let Ok(body) = serde_json::to_vec(msg)
            && let Ok(len) = u32::try_from(body.len())
        {
            out.push(0_u8);
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(&body);
        }
    }
    let trailer = b"{}";
    out.push(0x02);
    out.extend_from_slice(&2_u32.to_be_bytes());
    out.extend_from_slice(trailer);
    out
}

async fn spawn_stub_cube(fail_create: bool) -> (String, Arc<StubCube>) {
    let st = Arc::new(StubCube {
        files: Mutex::new(HashMap::new()),
        create_bodies: Mutex::new(Vec::new()),
        paused_ids: Mutex::new(Vec::new()),
        deleted_ids: Mutex::new(Vec::new()),
        states: Mutex::new(HashMap::new()),
        created: AtomicUsize::new(0),
        connected: AtomicUsize::new(0),
        paused: AtomicUsize::new(0),
        deleted: AtomicUsize::new(0),
        fail_create,
        transient_503_once: AtomicBool::new(false),
        listing_override: Mutex::new(None),
    });
    let s1 = Arc::clone(&st);
    let s2 = Arc::clone(&st);
    let s3 = Arc::clone(&st);
    let s4 = Arc::clone(&st);
    let s5 = Arc::clone(&st);
    let s6 = Arc::clone(&st);
    let s7 = Arc::clone(&st);

    let app = Router::new()
        .route(
            "/health",
            get(|| async { axum::Json(json!({"status": "ok"})) }),
        )
        .route(
            "/templates",
            get(|| async {
                axum::Json(json!([
                    {"templateID": "tpl-web", "aliases": ["rantai-web"], "status": "READY"},
                    {"templateID": "tpl-py", "aliases": ["rantai-py"], "status": "READY"}
                ]))
            }),
        )
        .route(
            "/sandboxes",
            post(move |axum::Json(body): axum::Json<Value>| {
                let s1 = Arc::clone(&s1);
                async move {
                    if s1.fail_create {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            axum::Json(json!({"code": 500, "message": "no more resource"})),
                        )
                            .into_response();
                    }
                    let n = s1.created.fetch_add(1, Ordering::SeqCst) + 1;
                    let id = format!("sbx-test-{n}");
                    if let Ok(mut list) = s1.create_bodies.lock() {
                        list.push(body);
                    }
                    if let Ok(mut states) = s1.states.lock() {
                        states.insert(id.clone(), "running".to_owned());
                    }
                    (
                        StatusCode::CREATED,
                        axum::Json(json!({
                            "sandboxID": id,
                            "envdAccessToken": format!("tok-{n}")
                        })),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/sandboxes/{id}/connect",
            post(move |Path(id): Path<String>| {
                let s6 = Arc::clone(&s6);
                async move {
                    if s6.transient_503_once.swap(false, Ordering::SeqCst) {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            [("Retry-After", "1")],
                            axum::Json(json!({"message": "pausing"})),
                        )
                            .into_response();
                    }
                    let exists = s6.states.lock().ok().is_some_and(|mut states| {
                        if states.contains_key(&id) {
                            states.insert(id.clone(), "running".to_owned());
                            true
                        } else {
                            false
                        }
                    });
                    if !exists {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    s6.connected.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "sandboxID": id,
                            "envdAccessToken": "tok-resumed"
                        })),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/sandboxes/{id}/pause",
            post(move |Path(id): Path<String>| {
                let s7 = Arc::clone(&s7);
                async move {
                    let ok = s7.states.lock().ok().is_some_and(|mut states| {
                        if states.contains_key(&id) {
                            states.insert(id.clone(), "paused".to_owned());
                            true
                        } else {
                            false
                        }
                    });
                    if !ok {
                        return StatusCode::NOT_FOUND;
                    }
                    s7.paused.fetch_add(1, Ordering::SeqCst);
                    if let Ok(mut list) = s7.paused_ids.lock() {
                        list.push(id);
                    }
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .route(
            "/sandboxes/{id}",
            delete(move |Path(id): Path<String>| {
                let s2 = Arc::clone(&s2);
                async move {
                    s2.deleted.fetch_add(1, Ordering::SeqCst);
                    if let Ok(mut states) = s2.states.lock() {
                        states.remove(&id);
                    }
                    if let Ok(mut list) = s2.deleted_ids.lock() {
                        list.push(id);
                    }
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .route(
            "/sandbox/{id}/{port}/files",
            post(
                move |Path((id, _port)): Path<(String, u16)>,
                      Query(q): Query<HashMap<String, String>>,
                      body: Bytes| {
                    let s3 = Arc::clone(&s3);
                    async move {
                        let path = q.get("path").cloned().unwrap_or_default();
                        if let Ok(mut map) = s3.files.lock() {
                            map.insert(format!("{id}:{path}"), body.to_vec());
                        }
                        StatusCode::OK
                    }
                },
            )
            .get(
                move |Path((id, _port)): Path<(String, u16)>,
                      Query(q): Query<HashMap<String, String>>| {
                    let s4 = Arc::clone(&s4);
                    async move {
                        let path = q.get("path").cloned().unwrap_or_default();
                        let bytes = s4
                            .files
                            .lock()
                            .ok()
                            .and_then(|m| m.get(&format!("{id}:{path}")).cloned());
                        match bytes {
                            Some(b) => (StatusCode::OK, b).into_response(),
                            None => StatusCode::NOT_FOUND.into_response(),
                        }
                    }
                },
            ),
        )
        .route(
            "/sandbox/{id}/{port}/process.Process/Start",
            post(move |Path((id, _port)): Path<(String, u16)>, body: Bytes| {
                let s5 = Arc::clone(&s5);
                async move {
                    let frame_json: Value = body
                        .get(5..)
                        .and_then(|b| serde_json::from_slice(b).ok())
                        .unwrap_or_else(|| json!({}));
                    let cmd = frame_json
                        .pointer("/process/cmd")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let args_str = frame_json
                        .pointer("/process/args")
                        .map(Value::to_string)
                        .unwrap_or_default();
                    let mut exit_code = 0_i32;
                    let stdout = if cmd == "python3" {
                        if let Ok(mut map) = s5.files.lock() {
                            map.insert(
                                format!("{id}:/work/out/chart.png"),
                                b"\x89PNG\r\n\x1a\nFAKEPNGDATA".to_vec(),
                            );
                        }
                        format!("KVM_PYTHON_OK:{id}\n")
                    } else if cmd == "bun" && args_str.contains("build.mjs") {
                        if let Ok(mut map) = s5.files.lock() {
                            map.insert(
                                format!("{id}:/work/out/bundle.js"),
                                b"console.log('react-ok');".to_vec(),
                            );
                            map.insert(
                                format!("{id}:/work/out/styles.css"),
                                b".p-4{padding:1rem}".to_vec(),
                            );
                        }
                        String::new()
                    } else if args_str.contains("basename") {
                        let override_ = s5
                            .listing_override
                            .lock()
                            .ok()
                            .and_then(|mut value| value.take());
                        match override_ {
                            Some((code, text)) => {
                                exit_code = code;
                                text
                            }
                            None => "chart.png\n".to_owned(),
                        }
                    } else {
                        String::new()
                    };
                    let resp = connect_bytes(&[
                        json!({"event": {"data": {"stdout": BASE64.encode(stdout)}}}),
                        json!({"event": {"end": {"exitCode": exit_code}}}),
                    ]);
                    (StatusCode::OK, resp).into_response()
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.ok();
    let addr = listener
        .as_ref()
        .and_then(|l| l.local_addr().ok())
        .map_or_else(|| "127.0.0.1:0".to_owned(), |a| a.to_string());
    if let Some(l) = listener {
        tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
    }
    (format!("http://{addr}"), st)
}

fn test_cube_config(base: &str, max_sessions: usize) -> CubeSandboxConfig {
    CubeSandboxConfig {
        api_url: base.to_owned(),
        proxy_url: base.to_owned(),
        api_key: None,
        web_template: "rantai-web".to_owned(),
        python_template: "rantai-py".to_owned(),
        envd_port: 49983,
        sandbox_timeout_secs: 60,
        auto_pause: true,
        idle_pause_secs: 180,
        session_max_ttl_secs: 7200,
        max_sessions,
    }
}

#[tokio::test]
async fn cubesandbox_client_probes_runs_python_builds_react_and_tears_down_microvm() {
    let (base, st) = spawn_stub_cube(false).await;
    let cfg = test_cube_config(&base, 16);
    let client = CubeSandboxClient::new(
        cfg.clone(),
        Duration::from_secs(10),
        Duration::from_secs(10),
    );

    let probe = client.probe_templates().await;
    assert!(probe.available);
    assert!(probe.web_template_ready);
    assert!(probe.python_template_ready);

    let exec = DockerSandboxExecutor::new(SandboxRuntimeConfig {
        mode: SandboxBackendMode::CubeSandbox,
        cubesandbox: Some(cfg),
        ..SandboxRuntimeConfig::default()
    });
    let status = exec.probe_status().await;
    assert_eq!(status.backend, "cubesandbox");
    assert_eq!(status.isolation, "cubesandbox-kvm-microvm");
    assert!(status.cubesandbox_available);
    assert!(status.cubesandbox_web_template_ready);
    assert!(status.cubesandbox_python_template_ready);
    assert!(status.cubesandbox_auto_pause);
    assert_eq!(status.cubesandbox_active_sessions, 0);

    let py = exec.run_code(CodeLanguage::Python, "print('hi')").await;
    assert!(py.is_ok(), "python run should succeed: {py:?}");
    if let Ok(res) = py {
        assert_eq!(res.exit_code, 0);
        assert!(!res.session_reused);
        assert_eq!(res.backend, "cubesandbox");
        assert!(res.stdout.contains("KVM_PYTHON_OK"));
        assert_eq!(res.outputs.len(), 1);
        assert_eq!(
            res.outputs
                .first()
                .map(|f| (f.filename.as_str(), f.mime_type.as_str())),
            Some(("chart.png", "image/png"))
        );
    }

    let built = exec
        .build_react_preview("export default function App(){return <div/>}", "Demo")
        .await;
    assert!(built.is_ok(), "react build should succeed: {built:?}");
    if let Ok(preview) = built {
        assert!(preview.html.contains("react-ok"));
        assert!(preview.html.contains(".p-4{padding:1rem}"));
    }

    // Every ephemeral microVM created MUST be destroyed cleanly.
    assert_eq!(st.created.load(Ordering::SeqCst), 2);
    assert_eq!(st.deleted.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn strict_cubesandbox_mode_fails_closed_when_scheduler_returns_no_resource() {
    let (base, _) = spawn_stub_cube(true).await;
    let exec = DockerSandboxExecutor::new(SandboxRuntimeConfig {
        mode: SandboxBackendMode::CubeSandbox,
        cubesandbox: Some(test_cube_config(&base, 16)),
        ..SandboxRuntimeConfig::default()
    });
    let err = exec.run_code(CodeLanguage::Python, "print(1)").await;
    assert!(matches!(err, Err(SandboxExecError::Unavailable(_))));
}

#[tokio::test]
async fn session_scoped_microvm_reuses_auto_pauses_resumes_and_recovers_from_eviction()
-> Result<(), &'static str> {
    let (base, st) = spawn_stub_cube(false).await;
    let exec = DockerSandboxExecutor::new(SandboxRuntimeConfig {
        mode: SandboxBackendMode::CubeSandbox,
        cubesandbox: Some(test_cube_config(&base, 16)),
        ..SandboxRuntimeConfig::default()
    });
    let scope = SandboxSessionScope::new(TenantId::new(), UserId::new(), "conv-alpha")
        .ok_or("valid scope")?;

    // Turn 1: creates a session microVM with lifecycle autoPause + autoResume.
    let turn1 = exec
        .run_code_in_session(&scope, CodeLanguage::Python, "x = 1", false)
        .await
        .map_err(|_| "turn 1 failed")?;
    assert!(!turn1.session_reused);
    assert_eq!(turn1.backend, "cubesandbox");
    assert!(turn1.stdout.contains("sbx-test-1"));
    assert_eq!(st.created.load(Ordering::SeqCst), 1);
    assert_eq!(st.deleted.load(Ordering::SeqCst), 0);

    // Verify native CubeAPI auto-pause lifecycle payload on POST /sandboxes.
    let first_req = st
        .create_bodies
        .lock()
        .ok()
        .and_then(|v| v.first().cloned())
        .ok_or("missing create body")?;
    assert_eq!(
        first_req
            .pointer("/lifecycle/onTimeout")
            .and_then(Value::as_str),
        Some("pause")
    );
    assert_eq!(
        first_req
            .pointer("/lifecycle/autoResume")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(first_req.get("timeout").and_then(Value::as_u64), Some(180));
    assert_eq!(
        first_req
            .get("allow_internet_access")
            .and_then(Value::as_bool),
        Some(false),
        "every microVM must enforce zero-egress"
    );

    // Pause explicitly -> RAM snapshot freed, then trigger transient 503 on resume -> retries & resumes!
    assert_eq!(exec.pause_session(&scope).await, 1);
    assert_eq!(st.paused.load(Ordering::SeqCst), 1);
    st.transient_503_once.store(true, Ordering::SeqCst);

    // Turn 2: connects/resumes same microVM (`sbx-test-1`), zero new VM created.
    let turn2 = exec
        .run_code_in_session(&scope, CodeLanguage::Python, "print(x)", false)
        .await
        .map_err(|_| "turn 2 failed")?;
    assert!(turn2.session_reused);
    assert!(turn2.stdout.contains("sbx-test-1"));
    assert_eq!(st.created.load(Ordering::SeqCst), 1);
    assert_eq!(st.connected.load(Ordering::SeqCst), 1);

    // Simulate server-side eviction (404 on /connect) -> transparently allocates sbx-test-2.
    if let Ok(mut states) = st.states.lock() {
        states.remove("sbx-test-1");
    }
    let turn3 = exec
        .run_code_in_session(&scope, CodeLanguage::Python, "print('recovered')", false)
        .await
        .map_err(|_| "turn 3 failed")?;
    assert!(!turn3.session_reused);
    assert!(turn3.stdout.contains("sbx-test-2"));
    assert_eq!(st.created.load(Ordering::SeqCst), 2);

    // Explicit reset destroys sbx-test-2 and creates sbx-test-3.
    let turn4 = exec
        .run_code_in_session(&scope, CodeLanguage::Python, "print('fresh')", true)
        .await
        .map_err(|_| "turn 4 failed")?;
    assert!(!turn4.session_reused);
    assert!(turn4.stdout.contains("sbx-test-3"));
    assert_eq!(st.created.load(Ordering::SeqCst), 3);
    assert_eq!(st.deleted.load(Ordering::SeqCst), 1);

    // Explicit destroy tears down sbx-test-3 cleanly.
    assert_eq!(exec.destroy_session(&scope).await, 1);
    assert_eq!(st.deleted.load(Ordering::SeqCst), 2);
    assert_eq!(exec.probe_status().await.cubesandbox_active_sessions, 0);
    Ok(())
}

#[tokio::test]
async fn session_microvms_are_strictly_isolated_across_tenants_and_users()
-> Result<(), &'static str> {
    let (base, st) = spawn_stub_cube(false).await;
    let exec = DockerSandboxExecutor::new(SandboxRuntimeConfig {
        mode: SandboxBackendMode::CubeSandbox,
        cubesandbox: Some(test_cube_config(&base, 16)),
        ..SandboxRuntimeConfig::default()
    });
    let tenant_a = TenantId::new();
    let tenant_b = TenantId::new();
    let user_1 = UserId::new();
    let user_2 = UserId::new();

    // Exact same session_id passed by different tenants and different users.
    let scope_a1 = SandboxSessionScope::new(tenant_a, user_1, "shared-conv").ok_or("a1")?;
    let scope_b1 = SandboxSessionScope::new(tenant_b, user_1, "shared-conv").ok_or("b1")?;
    let scope_a2 = SandboxSessionScope::new(tenant_a, user_2, "shared-conv").ok_or("a2")?;

    let r_a1 = exec
        .run_code_in_session(&scope_a1, CodeLanguage::Python, "print(1)", false)
        .await
        .map_err(|_| "a1 run")?;
    let r_b1 = exec
        .run_code_in_session(&scope_b1, CodeLanguage::Python, "print(1)", false)
        .await
        .map_err(|_| "b1 run")?;
    let r_a2 = exec
        .run_code_in_session(&scope_a2, CodeLanguage::Python, "print(1)", false)
        .await
        .map_err(|_| "a2 run")?;

    assert!(!r_a1.session_reused);
    assert!(!r_b1.session_reused);
    assert!(!r_a2.session_reused);
    assert_ne!(
        r_a1.stdout, r_b1.stdout,
        "tenants must never share a microVM"
    );
    assert_ne!(r_a1.stdout, r_a2.stdout, "users must never share a microVM");
    assert_eq!(st.created.load(Ordering::SeqCst), 3);

    // Tenant B destroying "shared-conv" MUST NOT affect Tenant A's microVM!
    assert_eq!(exec.destroy_session(&scope_b1).await, 1);
    let r_a1_again = exec
        .run_code_in_session(&scope_a1, CodeLanguage::Python, "print(2)", false)
        .await
        .map_err(|_| "a1 reuse")?;
    assert!(
        r_a1_again.session_reused,
        "Tenant A's microVM must remain intact after Tenant B destroys the same session_id"
    );
    assert_eq!(r_a1_again.stdout, r_a1.stdout);
    Ok(())
}

#[tokio::test]
async fn concurrent_same_session_runs_serialize_without_double_spawn_and_lru_caps_sessions()
-> Result<(), &'static str> {
    let (base, st) = spawn_stub_cube(false).await;
    let exec = Arc::new(DockerSandboxExecutor::new(SandboxRuntimeConfig {
        mode: SandboxBackendMode::CubeSandbox,
        cubesandbox: Some(test_cube_config(&base, 2)),
        ..SandboxRuntimeConfig::default()
    }));
    let tenant = TenantId::new();
    let user = UserId::new();
    let s1 = SandboxSessionScope::new(tenant, user, "race-session").ok_or("s1")?;

    // Fire 4 concurrent runs on the exact same session -> MUST spawn exactly 1 microVM!
    let (r1, r2, r3, r4) = tokio::join!(
        exec.run_code_in_session(&s1, CodeLanguage::Python, "print(1)", false),
        exec.run_code_in_session(&s1, CodeLanguage::Python, "print(2)", false),
        exec.run_code_in_session(&s1, CodeLanguage::Python, "print(3)", false),
        exec.run_code_in_session(&s1, CodeLanguage::Python, "print(4)", false),
    );
    let results = [
        r1.map_err(|_| "r1")?,
        r2.map_err(|_| "r2")?,
        r3.map_err(|_| "r3")?,
        r4.map_err(|_| "r4")?,
    ];
    let reused_count = results.iter().filter(|r| r.session_reused).count();
    assert_eq!(
        st.created.load(Ordering::SeqCst),
        1,
        "must not double-spawn"
    );
    assert_eq!(reused_count, 3, "exactly 1 fresh + 3 reused");

    // LRU cap (`max_sessions = 2`): adding s2 and s3 MUST evict and destroy s1's microVM.
    let s2 = SandboxSessionScope::new(tenant, user, "lru-2").ok_or("s2")?;
    let s3 = SandboxSessionScope::new(tenant, user, "lru-3").ok_or("s3")?;
    let _ = exec
        .run_code_in_session(&s2, CodeLanguage::Python, "print(2)", false)
        .await
        .map_err(|_| "s2 run")?;
    let _ = exec
        .run_code_in_session(&s3, CodeLanguage::Python, "print(3)", false)
        .await
        .map_err(|_| "s3 run")?;
    assert_eq!(
        st.deleted.load(Ordering::SeqCst),
        1,
        "LRU must destroy oldest session"
    );
    assert_eq!(exec.probe_status().await.cubesandbox_active_sessions, 2);
    Ok(())
}

#[tokio::test]
async fn a_failed_output_listing_is_reported_as_unlisted_not_as_no_outputs()
-> Result<(), &'static str> {
    let (base, st) = spawn_stub_cube(false).await;
    if let Ok(mut listing) = st.listing_override.lock() {
        *listing = Some((1, "chart.png\n".to_owned()));
    }
    let exec = DockerSandboxExecutor::new(SandboxRuntimeConfig {
        mode: SandboxBackendMode::CubeSandbox,
        cubesandbox: Some(test_cube_config(&base, 4)),
        ..SandboxRuntimeConfig::default()
    });
    let res = exec
        .run_code(CodeLanguage::Python, "print('hi')")
        .await
        .map_err(|_| "run")?;
    assert_eq!(res.exit_code, 0);
    assert!(
        res.outputs_unlisted,
        "a failed listing makes the outputs unknown"
    );
    assert!(res.outputs.is_empty());
    assert!(res.skipped_outputs.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_hidden_output_file_is_reported_as_excluded_by_name() -> Result<(), &'static str> {
    let (base, st) = spawn_stub_cube(false).await;
    if let Ok(mut listing) = st.listing_override.lock() {
        *listing = Some((0, "chart.png\n.hidden.png\n".to_owned()));
    }
    let exec = DockerSandboxExecutor::new(SandboxRuntimeConfig {
        mode: SandboxBackendMode::CubeSandbox,
        cubesandbox: Some(test_cube_config(&base, 4)),
        ..SandboxRuntimeConfig::default()
    });
    let res = exec
        .run_code(CodeLanguage::Python, "print('hi')")
        .await
        .map_err(|_| "run")?;
    assert!(!res.outputs_unlisted);
    assert!(
        res.outputs.iter().any(|f| f.filename == "chart.png"),
        "visible output kept: {:?}",
        res.outputs
    );
    assert!(
        res.skipped_outputs
            .iter()
            .any(|s| s.filename == ".hidden.png" && s.reason == "hidden"),
        "hidden file named in skipped: {:?}",
        res.skipped_outputs
    );
    Ok(())
}

/// Live KVM microVM end-to-end verification against a local CubeSandbox cluster.
/// Runs automatically when `RANTAI_CUBESANDBOX_API_URL` is set; skips cleanly otherwise.
#[tokio::test]
async fn live_cubesandbox_kvm_react_mermaid_python_session_pause_resume_and_zero_egress()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(cfg) = CubeSandboxConfig::from_env() else {
        return Ok(());
    };
    let exec = DockerSandboxExecutor::new(SandboxRuntimeConfig {
        mode: SandboxBackendMode::CubeSandbox,
        cubesandbox: Some(cfg),
        ..SandboxRuntimeConfig::default()
    });
    let status = exec.probe_status().await;
    if !status.cubesandbox_available
        || !status.cubesandbox_web_template_ready
        || !status.cubesandbox_python_template_ready
    {
        return Ok(());
    }

    // 1. Offline React + Tailwind v4 build inside `rantai-web` KVM microVM.
    let react = exec
        .build_react_preview(
            r#"import { useState } from "react";
import { Calculator } from "lucide-react";
export default function App() {
  const [n, setN] = useState(1);
  return <div className="p-6 bg-slate-900 text-white"><button onClick={() => setN(n+1)}><Calculator size={16}/> {n}</button></div>;
}"#,
            "Live KVM React",
        )
        .await?;
    assert!(react.html.contains("bg-slate-900"));
    assert!(react.html.contains("rantai-prism"));

    // 2. Offline Mermaid v11 build inside `rantai-web` KVM microVM.
    let mermaid = exec
        .build_mermaid_preview("graph TD; A[User]-->B[CubeSandbox KVM];", "Live KVM Arch")
        .await?;
    assert!(mermaid.html.contains("CubeSandbox KVM"));

    // 3. Session-scoped Python KVM microVM: Turn 1 (PNG + persistent file + zero-egress check),
    //    explicit pause to memory snapshot, Turn 2 transparent resume reading Turn 1's file!
    let scope = SandboxSessionScope::new(TenantId::new(), UserId::new(), "live-kvm-e2e")
        .ok_or("valid scope")?;
    let t1 = exec
        .run_code_in_session(
            &scope,
            CodeLanguage::Python,
            r#"import matplotlib.pyplot as plt, numpy as np, socket
open('/work/out/state.txt', 'w').write('SURVIVED_KVM_PAUSE_99')
plt.plot([1, 2, 3], [1, 4, 9])
plt.savefig('/work/out/plot.png')
try:
    socket.create_connection(('1.1.1.1', 443), timeout=1.5)
    egress = 'LEAKED'
except Exception:
    egress = 'BLOCKED'
print(f'KVM_T1 mean={np.mean([2,4,6])} egress={egress}')
"#,
            false,
        )
        .await?;
    assert_eq!(t1.exit_code, 0, "stderr: {}", t1.stderr);
    assert!(!t1.session_reused);
    assert_eq!(t1.backend, "cubesandbox");
    assert!(
        t1.stdout.contains("KVM_T1 mean=4.0 egress=BLOCKED"),
        "stdout: {}",
        t1.stdout
    );
    assert!(
        t1.outputs.iter().any(|f| {
            f.filename == "plot.png"
                && f.mime_type == "image/png"
                && f.bytes.starts_with(b"\x89PNG")
        }),
        "expected valid PNG output from KVM microVM"
    );

    assert_eq!(exec.pause_session(&scope).await, 1);

    let t2 = exec
        .run_code_in_session(
            &scope,
            CodeLanguage::Python,
            "print('KVM_T2:', open('/work/out/state.txt').read())",
            false,
        )
        .await?;
    assert_eq!(t2.exit_code, 0, "stderr: {}", t2.stderr);
    assert!(
        t2.session_reused,
        "Turn 2 must reuse/resume the same KVM microVM"
    );
    assert!(
        t2.stdout.contains("KVM_T2: SURVIVED_KVM_PAUSE_99"),
        "stdout: {}",
        t2.stdout
    );

    assert_eq!(exec.destroy_session(&scope).await, 1);
    Ok(())
}
