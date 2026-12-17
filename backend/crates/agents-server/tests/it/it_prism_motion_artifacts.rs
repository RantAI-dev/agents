//! Derived Motion stills/poster: post-commit child rendering, content-addressed storage,
//! idempotence and fail-closed unavailable state (M2 exit / §7.5 / §7.6).
use crate::common::*;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_prism::{motion_poster_object_key, motion_still_object_key};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use base64::Engine as _;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

const SOURCE_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEUlEQVR4nGP4z8DwH4QZYAwAR8oH+WdZbrcAAAAASUVORK5CYII=";

struct Fx {
    app: Router,
    pool: DbPool,
    tenant: TenantId,
    owner: UserId,
    tok: String,
    storage_root: PathBuf,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

fn source_png() -> Result<Vec<u8>, Box<dyn Error>> {
    Ok(base64::engine::general_purpose::STANDARD.decode(SOURCE_PNG_B64)?)
}

fn scene(hash: &str, bytes: usize, with_asset: bool) -> Value {
    let (assets, layers) = if with_asset {
        (
            json!([{
                "id": "pack", "fileId": "00000000-0000-4000-8000-000000000001",
                "hash": hash, "mime": "image/png", "bytes": bytes,
                "width": 2, "height": 2
            }]),
            json!([
                {
                    "id": "photo", "type": "image", "name": "Photo", "z": 1,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [200, 100, 400, 400],
                    "asset": "pack"
                },
                {
                    "id": "dot", "type": "shape", "name": "Dot", "z": 2,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [900, 500, 120, 120],
                    "shape": "ellipse", "fill": "#ff8a00"
                }
            ]),
        )
    } else {
        (
            json!([]),
            json!([{
                "id": "dot", "type": "shape", "name": "Dot", "z": 2,
                "inFrame": 0, "outFrameExclusive": 90, "box": [900, 500, 120, 120],
                "shape": "ellipse", "fill": "#ff8a00"
            }]),
        )
    };
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819,
        "assets": assets,
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": layers
        }]
    })
}

fn child_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AGENTS_MOTION_RENDER_BIN").map(PathBuf::from) {
        return path.is_file().then_some(path);
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().take(8) {
            candidates.push(ancestor.join("agents-motion-render"));
            candidates.push(ancestor.join("deps").join("agents-motion-render"));
        }
    }
    if let Some(target) = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from) {
        candidates.push(target.join("debug").join("agents-motion-render"));
    }
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/debug/agents-motion-render"),
    );
    candidates.into_iter().find(|candidate| candidate.is_file())
}

impl Fx {
    async fn child(storage_root: PathBuf) -> Result<Option<Self>, Box<dyn Error>> {
        if !crate::common::enter_motion_enabled_test().await? {
            return Ok(None);
        }
        let Some((migrator_url, app_url)) = pg_urls() else {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
            );
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(&app_url, 16).await?;
        let tenant = TenantId::new();
        let owner = UserId::new();
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Artifact Tenant')")
            .bind(tenant.as_uuid())
            .bind(format!("artifact-{}", tenant.as_uuid().simple()))
            .execute(migrator.raw_pool())
            .await?;
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Owner')")
            .bind(owner.as_uuid())
            .bind(format!(
                "artifact-{}@motion.local",
                owner.as_uuid().simple()
            ))
            .execute(migrator.raw_pool())
            .await?;
        let mut tx = migrator.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
             VALUES ($1, $2, $3, 'admin', 'active')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(owner.as_uuid())
        .execute(tx.conn())
        .await?;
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
        .bind(owner.as_uuid())
        .bind(role_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let tok =
            SessionService::issue_bearer_session(&pool, tenant, owner, ClientKind::Mobile, "owner")
                .await?
                .access_token;
        let storage = agents_server::storage::ObjectStore::local(&storage_root);
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            storage,
            ..AppState::default()
        });
        Ok(Some(Self {
            app,
            pool,
            tenant,
            owner,
            tok,
            storage_root,
        }))
    }

    async fn call(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
        idempotency_key: Option<&str>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.tok))
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(key) = idempotency_key {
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

    async fn fetch(&self, uri: &str) -> Result<(StatusCode, Vec<u8>), Box<dyn Error>> {
        let request = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.tok))
            .body(Body::empty())?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = response.into_body().collect().await?.to_bytes().to_vec();
        Ok((status, bytes))
    }

    async fn seed_asset(&self) -> Result<(Uuid, Vec<u8>), Box<dyn Error>> {
        let png = source_png()?;
        let hash = sha256_hex(&png);
        let attachment_id = Uuid::parse_str("00000000-0000-4000-8000-000000000001")?;
        let object_key = format!(
            "tenants/{}/files/{}/source.png",
            self.tenant.as_uuid(),
            attachment_id
        );
        let path = self.storage_root.join(&object_key);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, &png)?;
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner))
            .await?;
        sqlx::query(
            "INSERT INTO chat_attachments \
               (id, tenant_id, user_id, filename, mime_type, kind, byte_size, sha256, \
                object_key, extracted_text, page_count, visual_page_keys, is_incognito) \
             VALUES ($1, $2, $3, 'source.png', 'image/png', 'image', $4, $5, $6, '', 1, '[]', false)",
        )
        .bind(attachment_id)
        .bind(self.tenant.as_uuid())
        .bind(self.owner.as_uuid())
        .bind(i64::try_from(png.len()).unwrap_or(0))
        .bind(&hash)
        .bind(&object_key)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok((attachment_id, png))
    }

    async fn wait_ready(
        &self,
        prism_id: Uuid,
        version: i32,
    ) -> Result<(String, Option<String>), Box<dyn Error>> {
        let mut last = String::new();
        for _ in 0..120 {
            let mut tx = self
                .pool
                .begin_tenant(self.tenant, Some(self.owner))
                .await?;
            let row: Option<(String, Option<String>)> = sqlx::query_as(
                "SELECT state, error_code FROM prism_motion_artifacts \
                 WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
            )
            .bind(self.tenant.as_uuid())
            .bind(prism_id)
            .bind(version)
            .fetch_optional(tx.conn())
            .await?;
            tx.commit().await?;
            if let Some((state, error)) = row {
                last = state.clone();
                if state != "rendering" && state != "pending" {
                    return Ok((state, error));
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok((last, None))
    }
}

fn fake_ffmpeg(dir: &Path) -> Result<PathBuf, Box<dyn Error>> {
    let path = dir.join("fake-ffmpeg.sh");
    std::fs::write(
        &path,
        "#!/bin/sh\nprev=''\nsrc=''\nlast=''\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"-i\" ]; then src=\"$a\"; fi\n  prev=\"$a\"\n  last=\"$a\"\ndone\ncp \"$src\" \"$last\"\n",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(path)
}

#[tokio::test]
async fn motion_post_commit_renders_poster_and_normalized_still() -> Result<(), Box<dyn Error>> {
    if std::env::var("MOTION_ARTIFACT_RENDER_CHILD").is_err() {
        let Some(binary) = child_binary() else {
            eprintln!("skipped motion child render test: agents-motion-render not built");
            return Ok(());
        };
        let dir = std::env::temp_dir().join(format!("motion-artifact-test-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir)?;
        let ffmpeg = fake_ffmpeg(&dir)?;
        let exe = std::env::current_exe()?;
        let mut command = tokio::process::Command::new(exe);
        command
            .args([
                "motion_post_commit_renders_poster_and_normalized_still",
                "--nocapture",
            ])
            .env("MOTION_ARTIFACT_RENDER_CHILD", "1")
            .env("MOTION_RENDER_BIN", &binary)
            .env("MOTION_RENDER_FFMPEG", &ffmpeg)
            .env("MOTION_RENDER_SKIP_SELFTEST", "1")
            .env("MOTION_RENDER_TIMEOUT_MS", "30000");
        motion_pilots_on(&mut command);
        let output = command.output().await?;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            output.status.success(),
            "artifact child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }
    let storage_root =
        std::env::temp_dir().join(format!("motion-artifact-store-{}", Uuid::now_v7()));
    let Some(fx) = Fx::child(storage_root.clone()).await? else {
        return Ok(());
    };
    let (_attachment_id, png) = fx.seed_asset().await?;
    let hash = format!("sha256:{}", sha256_hex(&png));
    let body = scene(&hash, png.len(), true);
    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            Some(json!({
                "kind": "motion", "title": "Artifact Film", "entryFile": "motion.json",
                "bodyContent": body.to_string(), "files": []
            })),
            Some(&format!("artifact-create-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let prism_id = id(&value)?;
    let (state, error) = fx.wait_ready(prism_id, 1).await?;
    assert_eq!(state, "ready", "artifact not ready: {error:?}");
    assert_eq!(error, None);

    let (status, poster) = fx
        .fetch(&format!("/v1/prisms/{prism_id}/versions/1/motion/poster"))
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        poster.starts_with(b"\x89PNG\r\n\x1a\n"),
        "poster is not PNG"
    );
    let (status, still) = fx
        .fetch(&format!(
            "/v1/prisms/{prism_id}/versions/1/motion/stills/pack"
        ))
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(still, png);

    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    let (poster_sha, build_key, still_sha): (String, String, String) = sqlx::query_as(
        "SELECT a.poster_sha256, a.build_key, s.sha256 \
         FROM prism_motion_artifacts a \
         JOIN prism_motion_stills s ON s.tenant_id = a.tenant_id \
           AND s.prism_id = a.prism_id AND s.version = a.version AND s.asset_id = 'pack' \
         WHERE a.tenant_id = $1 AND a.prism_id = $2 AND a.version = 1",
    )
    .bind(fx.tenant.as_uuid())
    .bind(prism_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    let tenant_text = fx.tenant.as_uuid().to_string();
    assert_eq!(
        poster_sha,
        sha256_hex(&poster),
        "stored poster hash must match bytes"
    );
    assert_eq!(still_sha, sha256_hex(&png));
    assert_eq!(build_key.len(), 64);
    assert!(
        storage_root
            .join(motion_poster_object_key(&tenant_text, &poster_sha))
            .is_file()
    );
    assert!(
        storage_root
            .join(motion_still_object_key(&tenant_text, &still_sha))
            .is_file()
    );

    // A second version is produced independently and idempotently through the same child.
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/versions"),
            Some(json!({
                "expectedBaseVersion": 1,
                "bodyContent": scene(&hash, png.len(), true).to_string()
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let (state, _) = fx.wait_ready(prism_id, 2).await?;
    assert_eq!(state, "ready");
    let (status, _) = fx
        .fetch(&format!("/v1/prisms/{prism_id}/versions/2/motion/poster"))
        .await?;
    assert_eq!(status, StatusCode::OK);
    let _ = std::fs::remove_dir_all(&storage_root);
    Ok(())
}

#[tokio::test]
async fn motion_artifacts_mark_unavailable_instead_of_success() -> Result<(), Box<dyn Error>> {
    if std::env::var("MOTION_ARTIFACT_FAIL_CHILD").is_err() {
        let dir = std::env::temp_dir().join(format!("motion-artifact-fail-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir)?;
        let failing = dir.join("refuse.sh");
        std::fs::write(
            &failing,
            "#!/bin/sh\necho sandbox_unavailable >&2\nexit 3\n",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755))?;
        }
        let exe = std::env::current_exe()?;
        let mut command = tokio::process::Command::new(exe);
        command
            .args([
                "motion_artifacts_mark_unavailable_instead_of_success",
                "--nocapture",
            ])
            .env("MOTION_ARTIFACT_FAIL_CHILD", "1")
            .env("MOTION_RENDER_BIN", &failing)
            .env_remove("MOTION_RENDER_SKIP_SELFTEST")
            .env("MOTION_RENDER_TIMEOUT_MS", "10000");
        motion_pilots_on(&mut command);
        let output = command.output().await?;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            output.status.success(),
            "fail-closed child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }
    let storage_root =
        std::env::temp_dir().join(format!("motion-artifact-fail-store-{}", Uuid::now_v7()));
    let Some(fx) = Fx::child(storage_root).await? else {
        return Ok(());
    };
    let body = scene("sha256:unused", 0, false);
    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            Some(json!({
                "kind": "motion", "title": "Fail Film", "entryFile": "motion.json",
                "bodyContent": body.to_string(), "files": []
            })),
            Some(&format!("fail-create-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let prism_id = id(&value)?;
    let (state, error) = fx.wait_ready(prism_id, 1).await?;
    assert_eq!(state, "unavailable", "{error:?}");
    assert_eq!(error.as_deref(), Some("sandbox_unavailable"));
    let (status, _) = fx
        .fetch(&format!("/v1/prisms/{prism_id}/versions/1/motion/poster"))
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}
