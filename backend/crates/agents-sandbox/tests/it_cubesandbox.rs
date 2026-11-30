//! Integration tests for the Tencent CubeSandbox (E2B-compatible KVM microVM) client and
//! dual-mode `DockerSandboxExecutor` dispatch (`Auto` vs strict `CubeSandbox`).

use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use agents_sandbox::{
    CodeLanguage, CubeSandboxClient, CubeSandboxConfig, DockerSandboxExecutor, SandboxBackendMode,
    SandboxExecError, SandboxRuntimeConfig,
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
    created: AtomicUsize,
    deleted: AtomicUsize,
    fail_create: bool,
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
        created: AtomicUsize::new(0),
        deleted: AtomicUsize::new(0),
        fail_create,
    });
    let s1 = Arc::clone(&st);
    let s2 = Arc::clone(&st);
    let s3 = Arc::clone(&st);
    let s4 = Arc::clone(&st);
    let s5 = Arc::clone(&st);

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
            post(move || {
                let s1 = Arc::clone(&s1);
                async move {
                    if s1.fail_create {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            axum::Json(json!({"code": 500, "message": "no more resource"})),
                        )
                            .into_response();
                    }
                    s1.created.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::CREATED,
                        axum::Json(json!({
                            "sandboxID": "sbx-test-1",
                            "envdAccessToken": "tok-123"
                        })),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/sandboxes/{id}",
            delete(move |Path(_id): Path<String>| {
                let s2 = Arc::clone(&s2);
                async move {
                    s2.deleted.fetch_add(1, Ordering::SeqCst);
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .route(
            "/sandbox/{id}/{port}/files",
            post(
                move |Query(q): Query<HashMap<String, String>>, body: Bytes| {
                    let s3 = Arc::clone(&s3);
                    async move {
                        let path = q.get("path").cloned().unwrap_or_default();
                        if let Ok(mut map) = s3.files.lock() {
                            map.insert(path, body.to_vec());
                        }
                        StatusCode::OK
                    }
                },
            )
            .get(move |Query(q): Query<HashMap<String, String>>| {
                let s4 = Arc::clone(&s4);
                async move {
                    let path = q.get("path").cloned().unwrap_or_default();
                    let bytes = s4.files.lock().ok().and_then(|m| m.get(&path).cloned());
                    match bytes {
                        Some(b) => (StatusCode::OK, b).into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        )
        .route(
            "/sandbox/{id}/{port}/process.Process/Start",
            post(move |body: Bytes| {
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
                    let stdout = if cmd == "python3" {
                        if let Ok(mut map) = s5.files.lock() {
                            map.insert(
                                "/work/out/chart.png".to_owned(),
                                b"\x89PNG\r\n\x1a\nFAKEPNGDATA".to_vec(),
                            );
                        }
                        "KVM_PYTHON_OK\n"
                    } else if cmd == "bun" && args_str.contains("build.mjs") {
                        if let Ok(mut map) = s5.files.lock() {
                            map.insert(
                                "/work/out/bundle.js".to_owned(),
                                b"console.log('react-ok');".to_vec(),
                            );
                            map.insert(
                                "/work/out/styles.css".to_owned(),
                                b".p-4{padding:1rem}".to_vec(),
                            );
                        }
                        ""
                    } else if args_str.contains("basename") {
                        "chart.png\n"
                    } else {
                        ""
                    };
                    let resp = connect_bytes(&[
                        json!({"event": {"data": {"stdout": BASE64.encode(stdout)}}}),
                        json!({"event": {"end": {"exitCode": 0}}}),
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

#[tokio::test]
async fn cubesandbox_client_probes_runs_python_builds_react_and_tears_down_microvm() {
    let (base, st) = spawn_stub_cube(false).await;
    let cfg = CubeSandboxConfig {
        api_url: base.clone(),
        proxy_url: base,
        api_key: None,
        web_template: "rantai-web".to_owned(),
        python_template: "rantai-py".to_owned(),
        envd_port: 49983,
        sandbox_timeout_secs: 60,
    };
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

    let py = exec.run_code(CodeLanguage::Python, "print('hi')").await;
    assert!(py.is_ok(), "python run should succeed: {py:?}");
    if let Ok(res) = py {
        assert_eq!(res.exit_code, 0);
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

    // Every microVM created MUST be destroyed cleanly.
    assert_eq!(st.created.load(Ordering::SeqCst), 2);
    assert_eq!(st.deleted.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn strict_cubesandbox_mode_fails_closed_when_scheduler_returns_no_resource() {
    let (base, _) = spawn_stub_cube(true).await;
    let exec = DockerSandboxExecutor::new(SandboxRuntimeConfig {
        mode: SandboxBackendMode::CubeSandbox,
        cubesandbox: Some(CubeSandboxConfig {
            api_url: base.clone(),
            proxy_url: base,
            api_key: None,
            web_template: "rantai-web".to_owned(),
            python_template: "rantai-py".to_owned(),
            envd_port: 49983,
            sandbox_timeout_secs: 60,
        }),
        ..SandboxRuntimeConfig::default()
    });
    let err = exec.run_code(CodeLanguage::Python, "print(1)").await;
    assert!(matches!(err, Err(SandboxExecError::Unavailable(_))));
}
