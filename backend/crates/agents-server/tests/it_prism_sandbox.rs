//! Live PostgreSQL 18 + hardened Docker sandbox contract tests for Track 2:
//! - Selected-version public Prism sharing (v1 stays pinned even after v2 exists)
//! - Optimistic lock (`expectedBaseVersion` -> 409 Conflict) & server-synthesized manifests
//! - Honest `layoutStatus: "not_run"` / `layoutOk: false` when no browser layout report ran
//! - Live compiled offline React/Tailwind + Mermaid preview via `GET /v1/prisms/{id}/versions/{v}/render`
//! - Hardened `--network=none --read-only` Python execution (`POST /v1/prisms/{id}/run`) with
//!   tenant-authorized S3 PNG output delivery (`/v1/files/{id}/content`)

use std::error::Error;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

async fn seed_admin(migrator: &DbPool, pool: &DbPool) -> TestResult<(TenantId, UserId, String)> {
    let tenant = TenantId::new();
    let user = UserId::new();
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Prism Sandbox Corp')")
        .bind(tenant.as_uuid())
        .bind(format!("prism-sbx-{tenant}"))
        .execute(migrator.raw_pool())
        .await?;
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Prism Admin')")
        .bind(user.as_uuid())
        .bind(format!("prism-sbx-{user}@example.test"))
        .execute(migrator.raw_pool())
        .await?;
    {
        let mut tx = pool.begin_tenant(tenant, None).await?;
        let role = RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()]).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
             VALUES ($1, $2, $3, 'admin')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .execute(tx.conn())
        .await?;
        RbacStore::assign_role(&mut tx, user, role, None).await?;
        tx.commit().await?;
    }
    let tok = SessionService::issue_bearer_session(pool, tenant, user, ClientKind::Mobile, "ios")
        .await?
        .access_token;
    Ok((tenant, user, tok))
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
    if let Some(tok) = auth {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let bytes = body
        .map(|v| serde_json::to_vec(&v))
        .transpose()?
        .unwrap_or_default();
    Ok(app
        .clone()
        .oneshot(builder.body(Body::from(bytes))?)
        .await?)
}

async fn json_expect(
    app: &Router,
    method: Method,
    path: &str,
    auth: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> TestResult<Value> {
    let res = call(app, method.clone(), path, Some(auth), body).await?;
    let status = res.status();
    let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    assert_eq!(status, expected, "{method} {path}: {text}");
    if text.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(serde_json::from_str(&text)?)
    }
}

#[tokio::test]
async fn prism_versioned_share_optimistic_lock_deck_honesty_and_real_sandbox() -> TestResult {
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
    let (_, _, auth) = seed_admin(&migrator, &pool).await?;
    let (_, _, other_auth) = seed_admin(&migrator, &pool).await?;

    let (app, _) = build_router_and_openapi(AppState {
        db: Some(pool),
        ..AppState::default()
    });

    // 1. Honest deck validation: absent layoutReport MUST report layoutStatus="not_run", layoutOk=false.
    let unmeasured = json_expect(
        &app,
        Method::POST,
        "/v1/sandbox/validate-deck",
        &auth,
        Some(json!({
            "deck": {
                "title": "Q4 Review",
                "themeId": "default",
                "aspectRatio": "16:9",
                "slides": [{ "slideNumber": 1, "layoutKind": "title", "heading": "Hello", "bullets": [] }]
            }
        })),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(unmeasured.get("valid").and_then(Value::as_bool), Some(true));
    assert_eq!(
        unmeasured.get("layoutOk").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        unmeasured.get("layoutStatus").and_then(Value::as_str),
        Some("not_run")
    );

    // 2. Create HTML Prism v1 + v2, verify optimistic 409 lock + exact v1 public sharing!
    let v1_html = "<div><h1>VERSION_ONE_MARKER</h1></div>";
    let prism = json_expect(
        &app,
        Method::POST,
        "/v1/prisms",
        &auth,
        Some(json!({
            "kind": "html",
            "title": "Versioned Demo",
            "entryFile": "index.html",
            "files": [{
                "path": "index.html",
                "contentType": "text/html",
                "sizeBytes": v1_html.len(),
                "sha256Hex": agents_mcp::sha256_hex(v1_html)
            }],
            "bodyContent": v1_html
        })),
        StatusCode::OK,
    )
    .await?;
    let prism_id = prism
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing prism id")?;

    // Save v2 with bodyContent only (server auto-synthesizes manifest) + expectedBaseVersion=1.
    let v2 = json_expect(
        &app,
        Method::POST,
        &format!("/v1/prisms/{prism_id}/versions"),
        &auth,
        Some(json!({
            "bodyContent": "<div><h1>VERSION_TWO_MARKER</h1></div>",
            "expectedBaseVersion": 1
        })),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(v2.get("version").and_then(Value::as_i64), Some(2));

    // Stale expectedBaseVersion=1 MUST fail with 409 Conflict!
    let stale_res = call(
        &app,
        Method::POST,
        &format!("/v1/prisms/{prism_id}/versions"),
        Some(&auth),
        Some(json!({
            "bodyContent": "<div>stale</div>",
            "expectedBaseVersion": 1
        })),
    )
    .await?;
    assert_eq!(stale_res.status(), StatusCode::CONFLICT);

    // Non-existent version 99 on public-links MUST return 404.
    let missing_ver = call(
        &app,
        Method::POST,
        &format!("/v1/prisms/{prism_id}/public-links"),
        Some(&auth),
        Some(json!({ "ttlSeconds": 600, "version": 99 })),
    )
    .await?;
    assert_eq!(missing_ver.status(), StatusCode::NOT_FOUND);

    // Share EXACT version 1 -> `/s/{token}` MUST render VERSION_ONE_MARKER, NOT VERSION_TWO_MARKER!
    let link = json_expect(
        &app,
        Method::POST,
        &format!("/v1/prisms/{prism_id}/public-links"),
        &auth,
        Some(json!({ "ttlSeconds": 600, "version": 1 })),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(link.get("version").and_then(Value::as_i64), Some(1));
    let share_token = link
        .get("token")
        .and_then(Value::as_str)
        .ok_or("missing share token")?;
    let share_res = call(&app, Method::GET, &format!("/s/{share_token}"), None, None).await?;
    assert_eq!(share_res.status(), StatusCode::OK);
    let csp = share_res
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(csp.contains("connect-src 'none'"), "bad csp: {csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "bad csp: {csp}");
    let share_html = String::from_utf8(share_res.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(share_html.contains("VERSION_ONE_MARKER"));
    assert!(!share_html.contains("VERSION_TWO_MARKER"));
    assert!(share_html.contains("sandbox=\"allow-scripts\""));
    assert!(!share_html.contains("allow-same-origin"));

    // 3. Sandbox status + real hardened Docker React render + Python PNG output if images ready.
    let status = json_expect(
        &app,
        Method::GET,
        "/v1/sandbox/status",
        &auth,
        None,
        StatusCode::OK,
    )
    .await?;
    let isolation = status
        .get("isolation")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        matches!(
            isolation,
            "cubesandbox-kvm-microvm" | "docker-rootless-none-ro-capdrop"
        ),
        "unexpected sandbox isolation: {isolation}"
    );
    let web_ready = status
        .get("webImageReady")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let py_ready = status
        .get("pythonImageReady")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if web_ready {
        let tsx = r#"import { useState } from "react";
import { Calculator } from "lucide-react";
export default function App() {
  const [n, setN] = useState(1);
  return <div className="p-6 bg-slate-900 text-emerald-400"><button onClick={() => setN(n+1)}><Calculator size={16}/> {n}</button></div>;
}"#;
        let react_prism = json_expect(
            &app,
            Method::POST,
            "/v1/prisms",
            &auth,
            Some(json!({
                "kind": "react",
                "title": "Live Calculator",
                "entryFile": "App.tsx",
                "files": [{
                    "path": "App.tsx",
                    "contentType": "text/tsx",
                    "sizeBytes": tsx.len(),
                    "sha256Hex": agents_mcp::sha256_hex(tsx)
                }],
                "bodyContent": tsx
            })),
            StatusCode::OK,
        )
        .await?;
        let react_id = react_prism
            .get("id")
            .and_then(Value::as_str)
            .ok_or("missing react id")?;

        let render_res = call(
            &app,
            Method::GET,
            &format!("/v1/prisms/{react_id}/versions/1/render"),
            Some(&auth),
            None,
        )
        .await?;
        assert_eq!(render_res.status(), StatusCode::OK);
        let render_csp = render_res
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(render_csp.contains("connect-src 'none'"));
        let html = String::from_utf8(render_res.into_body().collect().await?.to_bytes().to_vec())?;
        assert!(html.contains("bg-slate-900"));
        assert!(html.contains("rantai-prism"));

        // Cross-tenant caller MUST NOT render another tenant's prism (404).
        let denied = call(
            &app,
            Method::GET,
            &format!("/v1/prisms/{react_id}/versions/1/render"),
            Some(&other_auth),
            None,
        )
        .await?;
        assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    }

    if py_ready {
        let py_src = "import matplotlib.pyplot as plt\nprint('PY_CALC_OK', 21 * 2)\nplt.plot([1,2,3],[2,4,6])\nplt.savefig('plot.png')\n";
        let code_prism = json_expect(
            &app,
            Method::POST,
            "/v1/prisms",
            &auth,
            Some(json!({
                "kind": "code",
                "title": "Sales Plot",
                "entryFile": "main.py",
                "files": [{
                    "path": "main.py",
                    "contentType": "text/plain",
                    "sizeBytes": py_src.len(),
                    "sha256Hex": agents_mcp::sha256_hex(py_src)
                }],
                "bodyContent": py_src
            })),
            StatusCode::OK,
        )
        .await?;
        let code_id = code_prism
            .get("id")
            .and_then(Value::as_str)
            .ok_or("missing code id")?;

        let run = json_expect(
            &app,
            Method::POST,
            &format!("/v1/prisms/{code_id}/run"),
            &auth,
            Some(json!({ "language": "python" })),
            StatusCode::OK,
        )
        .await?;
        assert_eq!(run.get("exitCode").and_then(Value::as_i64), Some(0));
        assert!(
            run.get("stdout")
                .and_then(Value::as_str)
                .unwrap_or("")
                .contains("PY_CALC_OK 42")
        );
        let output_url = run
            .get("outputs")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|o| o.get("contentUrl"))
            .and_then(Value::as_str)
            .ok_or("missing plot.png output")?;

        // Owner downloads generated PNG -> 200 image/png.
        let img_res = call(&app, Method::GET, output_url, Some(&auth), None).await?;
        assert_eq!(img_res.status(), StatusCode::OK);
        assert_eq!(
            img_res
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("image/png")
        );

        // Other tenant MUST be denied (404) on generated PNG output!
        let denied_img = call(&app, Method::GET, output_url, Some(&other_auth), None).await?;
        assert_eq!(denied_img.status(), StatusCode::NOT_FOUND);

        // Invalid sessionId MUST return 400 InvalidRequest.
        let bad_sess_run = call(
            &app,
            Method::POST,
            &format!("/v1/prisms/{code_id}/run"),
            Some(&auth),
            Some(json!({ "language": "python", "sessionId": "../escape" })),
        )
        .await?;
        assert_eq!(bad_sess_run.status(), StatusCode::BAD_REQUEST);
    }

    // 4. Sandbox session lifecycle routes: 401 unauthenticated, 400 invalid sessionId, 204 valid.
    let unauth_pause = call(
        &app,
        Method::POST,
        "/v1/sandbox/sessions/conv-1/pause",
        None,
        None,
    )
    .await?;
    assert_eq!(unauth_pause.status(), StatusCode::UNAUTHORIZED);

    let bad_pause = call(
        &app,
        Method::POST,
        "/v1/sandbox/sessions/bad%20id/pause",
        Some(&auth),
        None,
    )
    .await?;
    assert_eq!(bad_pause.status(), StatusCode::BAD_REQUEST);

    let ok_pause = call(
        &app,
        Method::POST,
        "/v1/sandbox/sessions/conv-1/pause",
        Some(&auth),
        None,
    )
    .await?;
    assert_eq!(ok_pause.status(), StatusCode::NO_CONTENT);

    let ok_del = call(
        &app,
        Method::DELETE,
        "/v1/sandbox/sessions/conv-1",
        Some(&auth),
        None,
    )
    .await?;
    assert_eq!(ok_del.status(), StatusCode::NO_CONTENT);

    Ok(())
}
