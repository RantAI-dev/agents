//! N11: confirmed Motion frame proofs re-check live access at delayed dispatch and after rendering,
//! bound the queue, and survive HTTP disconnects without leaking permits, children or temp roots.
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "fixed local fixtures assert test outcomes"
)]

use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::json;
use tokio::task::JoinHandle;
use tower::ServiceExt as _;
use uuid::Uuid;

use super::{Fx, SOURCE_PNG_B64, poster_png, proof_golden, proof_scene, proof_script};
use crate::common::pg_urls;
use base64::Engine as _;

type TestResult = Result<(StatusCode, HeaderMap, Vec<u8>), std::io::Error>;

fn spawn_proof(app: &axum::Router, uri: String, token: Option<String>) -> JoinHandle<TestResult> {
    let app = app.clone();
    tokio::spawn(async move {
        let mut builder = Request::builder().method(Method::GET).uri(uri);
        if let Some(token) = token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let request = builder
            .body(Body::from(Vec::new()))
            .map_err(std::io::Error::other)?;
        let response = app.oneshot(request).await.map_err(std::io::Error::other)?;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .map_err(std::io::Error::other)?
            .to_bytes()
            .to_vec();
        Ok((status, headers, bytes))
    })
}

fn marker_lines(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path)
        .map(|text| text.lines().filter(|line| !line.is_empty()).count())
        .unwrap_or(0)
}

fn temp_proof_roots() -> usize {
    std::fs::read_dir(std::env::temp_dir())
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("rantai-motion-proof-")
                })
                .count()
        })
        .unwrap_or(0)
}

async fn wait_for_marker(path: &std::path::Path, at_least: usize) {
    for _ in 0..300 {
        if marker_lines(path) >= at_least {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("marker {} did not reach {at_least}", path.display());
}

async fn enter_child(
    test_name: &str,
) -> Result<Option<std::path::PathBuf>, Box<dyn std::error::Error>> {
    if std::env::var("MOTION_PROOF_TEST_CHILD").ok().as_deref() == Some(test_name) {
        return Ok(Some(std::path::PathBuf::from(std::env::var(
            "MOTION_PROOF_TEST_DIR",
        )?)));
    }
    if pg_urls().is_none() {
        return Ok(None);
    }
    let dir = std::env::temp_dir().join(format!(
        "motion-proof-bound-{}-{}",
        Uuid::now_v7().simple(),
        test_name
    ));
    std::fs::create_dir_all(dir.join("golden"))?;
    std::fs::create_dir_all(dir.join("tmp"))?;
    for name in ["sola-f072.png", "sola-f359.png", "sola-f000.png"] {
        std::fs::copy(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../agents-motion/tests/golden")
                .join(name),
            dir.join("golden").join(name),
        )?;
    }
    let script = dir.join("proof-render.sh");
    std::fs::write(&script, proof_script())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    }
    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command
        .args([test_name, "--nocapture"])
        .env("MOTION_PROOF_TEST_CHILD", test_name)
        .env("MOTION_PROOF_TEST_DIR", &dir)
        .env("MOTION_RENDER_BIN", &script)
        .env("MOTION_RENDER_SKIP_SELFTEST", "1")
        .env("MOTION_RENDER_TIMEOUT_MS", "15000")
        .env("TMPDIR", dir.join("tmp"));
    crate::common::motion_pilots_on(&mut command);
    let output = command.output().await?;
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "proof boundary child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(None)
}

async fn setup_fx() -> Result<(Fx, Uuid, String, Vec<u8>, Vec<u8>), Box<dyn std::error::Error>> {
    let Some(fx) = Fx::new().await? else {
        return Err("database unavailable inside child".into());
    };
    let prism_id = fx
        .create_prism_of_kind(
            "motion",
            "Proof Boundary Film",
            "motion.json",
            &proof_scene().to_string(),
        )
        .await?;
    fx.grant(
        prism_id,
        json!({"principalKind": "user", "principalId": fx.viewer.as_uuid(), "accessLevel": "view"}),
    )
    .await?;
    let still = base64::engine::general_purpose::STANDARD.decode(SOURCE_PNG_B64)?;
    let poster = poster_png(1)?;
    fx.seed_version_media(prism_id, 1, &still, &poster).await?;
    let guest = format!("proof-bound-{}@external.example", Uuid::now_v7().simple());
    let token = fx.invite(prism_id, &guest, 1).await?;
    Ok((fx, prism_id, token, still, poster))
}

#[tokio::test]
async fn proof_delivery_rechecks_access_after_delay_and_while_child_blocked()
-> Result<(), Box<dyn std::error::Error>> {
    const NAME: &str = "proof_delivery_rechecks_access_after_delay_and_while_child_blocked";
    let Some(dir) = enter_child(NAME).await? else {
        return Ok(());
    };
    let (fx, prism_id, invite_token, _still, _poster) = setup_fx().await?;
    let golden = proof_golden("sola-f072.png")?;
    let uri = format!("/v1/prisms/{prism_id}/versions/1/motion/frames/72");
    let invite_uri = format!("/s/invite/{invite_token}/motion/frames/72");
    let frames_log = dir.join("frames.log");
    let started_log = dir.join("started.log");

    // Positive controls before the blocked phases.
    let (status, _, bytes) = fx.fetch_media(&uri, Some(&fx.tok_owner)).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, golden);
    let (status, _, bytes) = fx.fetch_media(&uri, Some(&fx.tok_viewer)).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, golden);
    let (status, _, bytes) = fx.fetch_media(&invite_uri, None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, golden);

    // Member revocation while the child is blocked: post-render recheck denies delivery.
    std::fs::write(dir.join("block"), b"1")?;
    let before_started = marker_lines(&started_log);
    let handle = spawn_proof(&fx.app, uri.clone(), Some(fx.tok_viewer.clone()));
    wait_for_marker(&started_log, before_started + 1).await;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "DELETE FROM resource_grants WHERE tenant_id = $1 AND resource_kind = 'prism' \
             AND resource_id = $2 AND principal_kind = 'user' AND principal_id = $3",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .bind(fx.viewer.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    std::fs::write(dir.join("release"), b"1")?;
    let (status, _, bytes) = handle.await??;
    assert_eq!(status, StatusCode::NOT_FOUND, "revoked member grant");
    assert_ne!(bytes, golden);
    std::fs::remove_file(dir.join("release"))?;
    std::fs::remove_file(dir.join("block"))?;
    fx.grant(
        prism_id,
        json!({"principalKind": "user", "principalId": fx.viewer.as_uuid(), "accessLevel": "view"}),
    )
    .await?;
    let (status, _, bytes) = fx.fetch_media(&uri, Some(&fx.tok_viewer)).await?;
    assert_eq!(status, StatusCode::OK, "restored member grant");
    assert_eq!(bytes, golden);

    // Invite revocation while the child is blocked.
    std::fs::write(dir.join("block"), b"1")?;
    let before_started = marker_lines(&started_log);
    let handle = spawn_proof(&fx.app, invite_uri.clone(), None);
    wait_for_marker(&started_log, before_started + 1).await;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_email_invites SET status = 'revoked' \
             WHERE tenant_id = $1 AND prism_id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    std::fs::write(dir.join("release"), b"1")?;
    let (status, _, _) = handle.await??;
    assert_eq!(status, StatusCode::NOT_FOUND, "revoked invite");
    std::fs::remove_file(dir.join("release"))?;
    std::fs::remove_file(dir.join("block"))?;
    let fresh_guest = format!(
        "proof-bound-fresh-{}@external.example",
        Uuid::now_v7().simple()
    );
    let fresh = fx.invite(prism_id, &fresh_guest, 1).await?;
    let (status, _, bytes) = fx
        .fetch_media(&format!("/s/invite/{fresh}/motion/frames/72"), None)
        .await?;
    assert_eq!(status, StatusCode::OK, "fresh invite positive");
    assert_eq!(bytes, golden);

    // Deleted Prism while the child is blocked.
    std::fs::write(dir.join("block"), b"1")?;
    let before_started = marker_lines(&started_log);
    let handle = spawn_proof(&fx.app, uri.clone(), Some(fx.tok_owner.clone()));
    wait_for_marker(&started_log, before_started + 1).await;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query("UPDATE prisms SET deleted_at = now() WHERE tenant_id = $1 AND id = $2")
            .bind(fx.tenant.as_uuid())
            .bind(prism_id)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    std::fs::write(dir.join("release"), b"1")?;
    let (status, _, _) = handle.await??;
    assert_eq!(status, StatusCode::NOT_FOUND, "deleted prism");
    std::fs::remove_file(dir.join("release"))?;
    std::fs::remove_file(dir.join("block"))?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query("UPDATE prisms SET deleted_at = NULL WHERE tenant_id = $1 AND id = $2")
            .bind(fx.tenant.as_uuid())
            .bind(prism_id)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let (status, _, bytes) = fx.fetch_media(&uri, Some(&fx.tok_owner)).await?;
    assert_eq!(status, StatusCode::OK, "restored prism");
    assert_eq!(bytes, golden);

    // Frozen asset grant expiring while the child is blocked.
    std::fs::write(dir.join("block"), b"1")?;
    let before_started = marker_lines(&started_log);
    let handle = spawn_proof(&fx.app, uri.clone(), Some(fx.tok_owner.clone()));
    wait_for_marker(&started_log, before_started + 1).await;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE chat_attachments SET expires_at = now() - interval '1 minute' \
             WHERE tenant_id = $1 AND id = '00000000-0000-4000-8000-000000000001'",
        )
        .bind(fx.tenant.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    std::fs::write(dir.join("release"), b"1")?;
    let (status, _, _) = handle.await??;
    assert_eq!(status, StatusCode::NOT_FOUND, "expired frozen file");
    std::fs::remove_file(dir.join("release"))?;
    std::fs::remove_file(dir.join("block"))?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE chat_attachments SET expires_at = NULL \
             WHERE tenant_id = $1 AND id = '00000000-0000-4000-8000-000000000001'",
        )
        .bind(fx.tenant.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, _, bytes) = fx.fetch_media(&uri, Some(&fx.tok_owner)).await?;
    assert_eq!(status, StatusCode::OK, "restored frozen file");
    assert_eq!(bytes, golden);

    // Build identity tampered while the child is blocked: the post-render recheck rejects it.
    let original_build: String = {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        let build: String = sqlx::query_scalar(
            "SELECT build_key FROM prism_motion_artifacts \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        build
    };
    std::fs::write(dir.join("block"), b"1")?;
    let before_started = marker_lines(&started_log);
    let handle = spawn_proof(&fx.app, uri.clone(), Some(fx.tok_owner.clone()));
    wait_for_marker(&started_log, before_started + 1).await;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_motion_artifacts SET build_key = repeat('0', 64) \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    std::fs::write(dir.join("release"), b"1")?;
    let (status, _, _) = handle.await??;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "build changed while rendering"
    );
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_motion_artifacts SET build_key = $3 \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .bind(&original_build)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    std::fs::remove_file(dir.join("release"))?;
    std::fs::remove_file(dir.join("block"))?;
    let (status, _, bytes) = fx.fetch_media(&uri, Some(&fx.tok_owner)).await?;
    assert_eq!(status, StatusCode::OK, "restored build identity");
    assert_eq!(bytes, golden);

    // Delayed dispatch: two active children block; the third wait's access is revoked before it
    // acquires a render slot, so it fails at dispatch without spawning a child.
    std::fs::write(dir.join("block"), b"1")?;
    let before_started = marker_lines(&started_log);
    let frames_before = marker_lines(&frames_log);
    let first = spawn_proof(&fx.app, uri.clone(), Some(fx.tok_owner.clone()));
    let second = spawn_proof(&fx.app, uri.clone(), Some(fx.tok_owner.clone()));
    wait_for_marker(&started_log, before_started + 2).await;
    let delayed = spawn_proof(&fx.app, uri.clone(), Some(fx.tok_viewer.clone()));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!delayed.is_finished(), "third request should wait in queue");
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "DELETE FROM resource_grants WHERE tenant_id = $1 AND resource_kind = 'prism' \
             AND resource_id = $2 AND principal_kind = 'user' AND principal_id = $3",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .bind(fx.viewer.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    std::fs::write(dir.join("release"), b"1")?;
    let (first_status, _, first_bytes) = first.await??;
    let (second_status, _, second_bytes) = second.await??;
    assert_eq!(first_status, StatusCode::OK);
    assert_eq!(second_status, StatusCode::OK);
    assert_eq!(first_bytes, golden);
    assert_eq!(second_bytes, golden);
    let delayed_result = tokio::time::timeout(Duration::from_secs(5), delayed)
        .await
        .map_err(|_| "delayed proof request did not finish")??;
    let (status, _, bytes) = delayed_result?;
    assert_eq!(status, StatusCode::NOT_FOUND, "revoked delayed dispatch");
    assert_ne!(bytes, golden);
    assert_eq!(
        marker_lines(&frames_log) - frames_before,
        2,
        "revoked delayed request must not spawn a proof child"
    );
    std::fs::remove_file(dir.join("release"))?;
    std::fs::remove_file(dir.join("block"))?;
    fx.grant(
        prism_id,
        json!({"principalKind": "user", "principalId": fx.viewer.as_uuid(), "accessLevel": "view"}),
    )
    .await?;
    let (status, _, bytes) = fx.fetch_media(&uri, Some(&fx.tok_viewer)).await?;
    assert_eq!(status, StatusCode::OK, "restored delayed viewer positive");
    assert_eq!(bytes, golden);
    Ok(())
}

#[tokio::test]
async fn proof_delivery_bounds_queue_and_survives_disconnect()
-> Result<(), Box<dyn std::error::Error>> {
    const NAME: &str = "proof_delivery_bounds_queue_and_survives_disconnect";
    let Some(dir) = enter_child(NAME).await? else {
        return Ok(());
    };
    let (fx, prism_id, _token, _still, _poster) = setup_fx().await?;
    let golden = proof_golden("sola-f072.png")?;
    let uri = format!("/v1/prisms/{prism_id}/versions/1/motion/frames/72");
    let frames_log = dir.join("frames.log");
    let started_log = dir.join("started.log");
    let finished_log = dir.join("finished.log");

    // Wrong index: a valid PNG at the wrong frame name is never delivered.
    std::fs::write(dir.join("wrong_index"), b"1")?;
    let (status, _, _) = fx.fetch_media(&uri, Some(&fx.tok_owner)).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "wrong index only");
    std::fs::write(dir.join("wrong_index_extra"), b"1")?;
    let (status, _, _) = fx.fetch_media(&uri, Some(&fx.tok_owner)).await?;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "wrong index plus correct index"
    );
    std::fs::remove_file(dir.join("wrong_index_extra"))?;
    std::fs::remove_file(dir.join("wrong_index"))?;
    let (status, _, bytes) = fx.fetch_media(&uri, Some(&fx.tok_owner)).await?;
    assert_eq!(status, StatusCode::OK, "restored index positive");
    assert_eq!(bytes, golden);

    // Queue bound: 12 simultaneous requests exceed the 8 job slots; excess fails fast with 429.
    std::fs::write(dir.join("block"), b"1")?;
    let before_started = marker_lines(&started_log);
    let mut handles = Vec::new();
    for _ in 0..12 {
        handles.push(spawn_proof(
            &fx.app,
            uri.clone(),
            Some(fx.tok_owner.clone()),
        ));
    }
    wait_for_marker(&started_log, before_started + 2).await;
    let mut rejected_fast = 0;
    for _ in 0..200 {
        rejected_fast = handles.iter().filter(|handle| handle.is_finished()).count();
        if rejected_fast >= 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        rejected_fast >= 1,
        "bound queue must reject excess waiting work promptly"
    );
    std::fs::write(dir.join("release"), b"1")?;
    let mut ok = 0;
    let mut limited = 0;
    for handle in handles {
        let (status, _, bytes) = handle.await??;
        if status == StatusCode::OK {
            assert_eq!(bytes, golden);
            ok += 1;
        } else if status == StatusCode::TOO_MANY_REQUESTS {
            limited += 1;
        } else {
            panic!("unexpected queue response {status}");
        }
    }
    assert!(limited >= 1, "queue bound rejected at least one request");
    assert!(
        (2..=8).contains(&ok),
        "bounded active/queued successes: {ok}"
    );
    std::fs::remove_file(dir.join("release"))?;
    std::fs::remove_file(dir.join("block"))?;

    // Disconnect: dropping the HTTP future while the child is blocked still completes teardown
    // and releases permits; a later request succeeds and no proof temp root remains.
    let before_frames = marker_lines(&frames_log);
    let before_finished = marker_lines(&finished_log);
    let before_started = marker_lines(&started_log);
    std::fs::write(dir.join("block"), b"1")?;
    let handle = spawn_proof(&fx.app, uri.clone(), Some(fx.tok_owner.clone()));
    wait_for_marker(&started_log, before_started + 1).await;
    handle.abort();
    let _ = handle.await;
    std::fs::write(dir.join("release"), b"1")?;
    for _ in 0..300 {
        if marker_lines(&frames_log) > before_frames
            && marker_lines(&finished_log) > before_finished
            && temp_proof_roots() == 0
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        marker_lines(&finished_log) > before_finished,
        "owned proof job must finish after HTTP disconnect"
    );
    assert_eq!(temp_proof_roots(), 0, "proof root leaked after disconnect");
    std::fs::remove_file(dir.join("release"))?;
    std::fs::remove_file(dir.join("block"))?;
    let (status, _, bytes) = fx.fetch_media(&uri, Some(&fx.tok_owner)).await?;
    assert_eq!(status, StatusCode::OK, "request after disconnect");
    assert_eq!(bytes, golden);
    assert_eq!(
        temp_proof_roots(),
        0,
        "proof root leaked after restored request"
    );
    Ok(())
}
