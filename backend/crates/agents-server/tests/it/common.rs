//! Scaffolding shared by the `agents-server` acceptance suites: database guards, session tokens,
//! request builders and body readers. Suite-specific fixtures stay in their own module.

use std::error::Error;
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tower::ServiceExt;
use uuid::Uuid;

pub type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// The migrator and application URLs, or `None` outside CI when the database is not configured.
pub fn pg_urls() -> Option<(String, String)> {
    let migrator = std::env::var("MIGRATOR_DATABASE_URL").ok()?;
    let app = std::env::var("DATABASE_URL").ok()?;
    Some((migrator, app))
}

/// [`pg_urls`] that fails loudly when CI is configured without a database.
pub fn require_pg() -> Option<(String, String)> {
    match pg_urls() {
        Some(urls) => Some(urls),
        None => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
            );
            None
        }
    }
}

pub async fn token(pool: &DbPool, tenant: TenantId, user: UserId) -> TestResult<String> {
    Ok(
        SessionService::issue_bearer_session(pool, tenant, user, ClientKind::Mobile, "ios")
            .await?
            .access_token,
    )
}

pub async fn send(app: &Router, req: Request<Body>) -> TestResult<(StatusCode, String)> {
    let res: Response = app.clone().oneshot(req).await?;
    let status = res.status();
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok((status, String::from_utf8(bytes.to_vec())?))
}

pub fn request(method: Method, uri: &str, token: &str) -> TestResult<Request<Body>> {
    Ok(Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())?)
}

pub fn request_json(
    method: Method,
    uri: &str,
    token: &str,
    body: Value,
) -> TestResult<Request<Body>> {
    Ok(Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))?)
}

/// Like [`request_json`], for call sites that still hold the body by reference.
pub fn request_json_ref(
    method: Method,
    uri: &str,
    token: &str,
    body: &Value,
) -> TestResult<Request<Body>> {
    Ok(Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))?)
}

/// A request with a bearer token and an optional JSON body held by reference.
pub fn request_with_body(
    method: Method,
    uri: &str,
    token: &str,
    body: Option<&Value>,
) -> TestResult<Request<Body>> {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    match body {
        Some(value) => Ok(builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(value.to_string()))?),
        None => Ok(builder.body(Body::empty())?),
    }
}

pub async fn body_json<T: for<'de> Deserialize<'de>>(res: Response) -> TestResult<T> {
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok(serde_json::from_slice(&bytes)?)
}

pub async fn body_text(res: Response) -> TestResult<String> {
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok(String::from_utf8(bytes.to_vec())?)
}

pub async fn call_optional(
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

pub async fn call(
    app: &Router,
    method: Method,
    path: &str,
    auth: &str,
    body: Option<Value>,
) -> TestResult<Response> {
    call_optional(app, method, path, Some(auth), body).await
}

pub async fn json_expect(
    app: &Router,
    method: Method,
    path: &str,
    auth: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> TestResult<Value> {
    let res = call_optional(app, method.clone(), path, Some(auth), body).await?;
    let status = res.status();
    let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    assert_eq!(status, expected, "{method} {path}: {text}");
    if text.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(serde_json::from_str(&text)?)
    }
}

pub async fn read_http_body(stream: &mut tokio::net::TcpStream) -> Option<String> {
    let mut buf: Vec<u8> = Vec::new();
    let header_end = loop {
        let mut chunk = [0_u8; 4096];
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .ok()?
            .ok()?;
        if read == 0 {
            return None;
        }
        buf.extend_from_slice(chunk.get(..read).unwrap_or(&[]));
        if let Some(position) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
            break position.saturating_add(4);
        }
    };
    let content_length = std::str::from_utf8(buf.get(..header_end).unwrap_or(&[]))
        .ok()
        .and_then(|headers| {
            headers.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
        })
        .unwrap_or(0);
    while buf.len() < header_end.saturating_add(content_length) {
        let mut chunk = [0_u8; 4096];
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .ok()?
            .ok()?;
        if read == 0 {
            break;
        }
        buf.extend_from_slice(chunk.get(..read).unwrap_or(&[]));
    }
    Some(String::from_utf8_lossy(buf.get(header_end..).unwrap_or(&[])).into_owned())
}

pub fn id(value: &Value) -> TestResult<Uuid> {
    Ok(serde_json::from_value(
        value.get("id").ok_or("missing id")?.clone(),
    )?)
}

pub fn tool<'a>(server: &'a Value, name: &str) -> TestResult<&'a Value> {
    server
        .get("tools")
        .and_then(Value::as_array)
        .and_then(|tools| {
            tools
                .iter()
                .find(|tool| tool.get("toolName").and_then(Value::as_str) == Some(name))
        })
        .ok_or_else(|| format!("missing tool {name} in {server}").into())
}

pub fn tool_id(server: &Value, name: &str) -> TestResult<Uuid> {
    id(tool(server, name)?)
}

pub fn at<'a>(value: &'a Value, pointer: &str) -> TestResult<&'a Value> {
    value
        .pointer(pointer)
        .ok_or_else(|| format!("missing {pointer} in {value}").into())
}

pub fn step_status(run: &Value, index: usize) -> TestResult<&str> {
    Ok(at(run, &format!("/stepStates/{index}/status"))?
        .as_str()
        .ok_or("step status is not a string")?)
}

pub fn arr(value: &Value, key: &str) -> TestResult<Vec<Value>> {
    Ok(value
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("missing array {key}"))?
        .clone())
}

pub async fn new_tenant(pool: &DbPool, label: &str) -> TestResult<TenantId> {
    let tenant = TenantId::new();
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, $3)")
        .bind(tenant.as_uuid())
        .bind(format!("{label}-{tenant}"))
        .bind(format!("{label} {tenant}"))
        .execute(pool.raw_pool())
        .await?;
    Ok(tenant)
}

pub async fn new_user(pool: &DbPool, label: &str) -> TestResult<UserId> {
    let user = UserId::new();
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
        .bind(user.as_uuid())
        .bind(format!("{label}-{user}@example.test"))
        .bind(label)
        .execute(pool.raw_pool())
        .await?;
    Ok(user)
}

pub async fn add_membership(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    role_slug: &str,
) -> TestResult<()> {
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    sqlx::query(
        "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
         VALUES ($1, $2, $3, $4, 'active')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .bind(role_slug)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn grant_admin(pool: &DbPool, tenant: TenantId, user: UserId) -> TestResult<()> {
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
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
    .bind(user.as_uuid())
    .bind(role_id)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO resource_grants \
           (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
         VALUES ($1, $2, 'tenant', $3, 'user', $4, 'admin')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Explicit opt-in for Motion pilot capabilities inside integration test processes only.
/// Production binaries keep the switches off unless their own environment opts in.
pub(crate) fn motion_pilots_on(command: &mut tokio::process::Command) {
    command.env("MOTION_TEST_PILOTS", "1");
    for var in [
        "MOTION_AUTHORING",
        "MOTION_REVIEW",
        "MOTION_PROPOSALS",
        "MOTION_EXPORT",
    ] {
        command.env(var, "on");
    }
}

/// Re-executes the current test with explicit Motion pilot opt-in unless already in that child.
pub(crate) async fn enter_motion_enabled_test() -> TestResult<bool> {
    if std::env::var("MOTION_TEST_PILOTS").ok().as_deref() == Some("1") {
        return Ok(true);
    }
    if pg_urls().is_none() {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(false);
    }
    let test_name = std::thread::current()
        .name()
        .ok_or("test thread is unnamed")?
        .to_owned();
    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command.args([test_name.as_str(), "--exact", "--nocapture"]);
    motion_pilots_on(&mut command);
    let output = command.output().await?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "motion-enabled test child {test_name} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(false)
}

/// Re-executes the current integration test in a child process with the supplied environment.
/// Returns `true` inside the child, `false` after a parent child run succeeded, or `false` when
/// the database is unconfigured outside CI.
pub(crate) async fn enter_child_with_env(
    test_name: &str,
    flag: &str,
    envs: &[(&str, String)],
) -> TestResult<bool> {
    if std::env::var(flag).ok().as_deref() == Some(test_name) {
        return Ok(true);
    }
    if pg_urls().is_none() {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(false);
    }
    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command
        .args([test_name, "--nocapture"])
        .env(flag, test_name);
    motion_pilots_on(&mut command);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command.output().await?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "{test_name} child failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(false)
}

/// Writes a deterministic prepare-profile renderer: a valid 1280x720 poster plus one still per
/// source asset. Enough for Motion 1920x1080 draft/proposal tests that need a successful child.
pub(crate) fn fake_motion_renderer(dir: &std::path::Path) -> TestResult<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(dir)?;
    let golden = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../agents-motion/tests/golden/sola-f300.png");
    assert!(golden.is_file(), "missing golden poster fixture");
    let script = dir.join("fake-motion-render.sh");
    let text = format!(
        "#!/bin/sh\nset -eu\nout=\"$MOTION_RENDER_OUT\"\nin=\"$MOTION_RENDER_IN\"\nmkdir -p \"$out/stills\"\ncp '{}' \"$out/poster.png\"\nif [ -d \"$in/sources\" ]; then\n  for f in \"$in\"/sources/*; do\n    [ -e \"$f\" ] || continue\n    cp \"$f\" \"$out/stills/$(basename \"$f\").png\"\n  done\nfi\n",
        golden.display()
    );
    std::fs::write(&script, text)?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(script)
}
