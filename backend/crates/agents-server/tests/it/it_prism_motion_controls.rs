//! Milestone 6 capability switches: each switch refuses new work for a disabled tenant while a
//! positive-control tenant succeeds, and reads still work for the disabled tenant.

use crate::motion_controls_support::{Fx, TestResult, error_code, sha256_hex};
use crate::motion_proposal_support::{can_anchor, motion_reply, scene_multi};

use agents_worker::motion::{MotionExportClaim, ProposalLlmConfig, sweep_motion_proposals_tenant};
use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

async fn enter(test_name: &str, env_var: &str) -> TestResult<Option<Fx>> {
    if std::env::var("MOTION_CONTROLS_CHILD").ok().as_deref() == Some(test_name) {
        return Ok(Some(Fx::from_env().await?));
    }
    if crate::common::pg_urls().is_none() {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(None);
    }
    let tenant_a = Uuid::now_v7();
    let tenant_b = Uuid::now_v7();
    let renderer_dir =
        std::env::temp_dir().join(format!("motion-controls-render-{}", Uuid::now_v7()));
    let renderer = crate::common::fake_motion_renderer(&renderer_dir)?;
    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command
        .args([test_name, "--nocapture"])
        .env("MOTION_CONTROLS_CHILD", test_name)
        .env("MOTION_TEST_TENANT_A", tenant_a.to_string())
        .env("MOTION_TEST_TENANT_B", tenant_b.to_string())
        .env("MOTION_RENDER_BIN", &renderer)
        .env("MOTION_RENDER_SKIP_SELFTEST", "1")
        .env("MOTION_RENDER_TIMEOUT_MS", "30000");
    crate::common::motion_pilots_on(&mut command);
    command.env(env_var, tenant_b.to_string());
    let output = command.output().await?;
    let _ = std::fs::remove_dir_all(&renderer_dir);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "motion controls child failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(None)
}

fn rotation_op() -> Value {
    json!({
        "op": "replaceKeys",
        "sceneId": "reveal",
        "layerId": "can",
        "property": "rotation",
        "keys": [{"frame": 0, "value": 0, "ease": "hold"}]
    })
}

async fn assert_me_flag(fx: &Fx, token: &str, field: &str, expected: bool) -> TestResult<()> {
    let (status, value, _) = fx
        .call(Method::GET, "/v1/me", Some(token), None, None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value
            .pointer(&format!("/motion/{field}"))
            .and_then(Value::as_bool),
        Some(expected),
        "{value}"
    );
    Ok(())
}

#[tokio::test]
async fn motion_authoring_switch_gates_storyboard_and_artifact_creation() -> TestResult {
    let Some(fx) = enter(
        "motion_authoring_switch_gates_storyboard_and_artifact_creation",
        "MOTION_AUTHORING",
    )
    .await?
    else {
        return Ok(());
    };
    assert_me_flag(&fx, &fx.tok_a, "authoring", false).await?;
    assert_me_flag(&fx, &fx.tok_b, "authoring", true).await?;
    let (chat_a, board_a) = fx.seed_storyboard(fx.tenant_a, fx.owner_a).await?;
    let (chat_b, board_b) = fx.seed_storyboard(fx.tenant_b, fx.owner_b).await?;

    // Disabled tenant: Create draft is refused with the typed error; read still works.
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat_a}/motion/storyboards/{board_a}/draft"),
            Some(&fx.tok_a),
            Some(json!({"expectedRevision": 1})),
            Some(&format!("draft-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "motion_disabled");
    let (status, read, _) = fx
        .call(
            Method::GET,
            &format!("/v1/chats/{chat_a}/motion/storyboards/{board_a}"),
            Some(&fx.tok_a),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(fx.motion_prism_count(fx.tenant_a).await?, 0);

    // Positive control: tenant B builds v1.
    fx.stub.enqueue(&scene_multi().to_string())?;
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat_b}/motion/storyboards/{board_b}/draft"),
            Some(&fx.tok_b),
            Some(json!({"expectedRevision": 1})),
            Some(&format!("draft-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    let ready = fx.wait_storyboard(&fx.tok_b, chat_b, board_b).await?;
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    assert_eq!(fx.motion_prism_count(fx.tenant_b).await?, 1);

    // Motion artifact generation from chat: disabled tenant is refused with the typed error and
    // saves no Motion Prism; tenant B succeeds.
    let chat_a2 = fx.create_chat(&fx.tok_a, "Artifact A").await?;
    let (status, body) = fx
        .post_chat_message(
            &fx.tok_a,
            chat_a2,
            json!({
                "content": "Make a film.",
                "prismIntent": {"create": {"kind": "motion"}}
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("motion_disabled"), "{body}");
    assert_eq!(fx.motion_prism_count(fx.tenant_a).await?, 0);
    let chat_b2 = fx.create_chat(&fx.tok_b, "Artifact B").await?;
    let artifact_b = format!(
        "<rantai-artifact id=\"film-b\" kind=\"motion\" title=\"Film B\">{}</rantai-artifact>",
        scene_multi()
    );
    fx.stub.enqueue(&artifact_b)?;
    let (status, body) = fx
        .post_chat_message(
            &fx.tok_b,
            chat_b2,
            json!({
                "content": "Make a film.",
                "prismIntent": {"create": {"kind": "motion"}}
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("event: done"), "{body}");
    assert!(fx.motion_prism_count(fx.tenant_b).await? >= 2);
    Ok(())
}

#[tokio::test]
async fn motion_review_switch_gates_member_and_invite_comments() -> TestResult {
    let Some(fx) = enter(
        "motion_review_switch_gates_member_and_invite_comments",
        "MOTION_REVIEW",
    )
    .await?
    else {
        return Ok(());
    };
    assert_me_flag(&fx, &fx.tok_a, "review", false).await?;
    assert_me_flag(&fx, &fx.tok_b, "review", true).await?;
    let prism_a = fx.create_motion_prism(&fx.tok_a, &scene_multi()).await?;
    let prism_b = fx.create_motion_prism(&fx.tok_b, &scene_multi()).await?;
    let anchor = can_anchor();

    // Disabled tenant cannot create a root comment; B can.
    let body = json!({
        "version": 1,
        "anchorKind": "motion",
        "anchor": anchor,
        "body": "Keep it upright.",
    });
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_a}/comments"),
            Some(&fx.tok_a),
            Some(body.clone()),
            Some(&format!("root-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "motion_disabled");
    let root_b = fx
        .add_root(&fx.tok_b, prism_b, &anchor, "Keep it upright.")
        .await?;

    // Reply on a disabled tenant is refused; positive control reply in B succeeds.
    let root_a = Uuid::now_v7();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner_a)).await?;
        sqlx::query(
            "INSERT INTO prism_comments \
               (id, tenant_id, prism_id, version, author_user_id, author_label, anchor_kind, \
                anchor_json, body, status, revision) \
             VALUES ($1, $2, $3, 1, $4, 'Owner A', 'motion', $5, 'root', 'open', 1)",
        )
        .bind(root_a)
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_a)
        .bind(fx.owner_a.as_uuid())
        .bind(&anchor)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_a}/comments"),
            Some(&fx.tok_a),
            Some(json!({"body": "Reply A", "parentId": root_a})),
            Some(&format!("reply-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "motion_disabled");
    let (status, reply_b, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_b}/comments"),
            Some(&fx.tok_b),
            Some(json!({"body": "Reply B", "parentId": root_b.id})),
            Some(&format!("reply-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{reply_b}");

    // Listing comments remains readable for the disabled tenant.
    let (status, list_a, _) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_a}/comments"),
            Some(&fx.tok_a),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{list_a}");

    // Invite review: reads work, posting is refused for A and accepted for B.
    let token_a = fx
        .invite_token(&fx.tok_a, prism_a, "guest-a@example.test")
        .await?;
    let token_b = fx
        .invite_token(&fx.tok_b, prism_b, "guest-b@example.test")
        .await?;
    let (status, list_invite, _) = fx
        .call(
            Method::GET,
            &format!("/s/invite/{token_a}/comments"),
            None,
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{list_invite}");
    let invite_body = json!({
        "version": 1,
        "anchorKind": "motion",
        "anchor": anchor,
        "body": "Guest note.",
    });
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/s/invite/{token_a}/comments"),
            None,
            Some(invite_body.clone()),
            Some(&format!("guest-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "motion_disabled");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/s/invite/{token_b}/comments"),
            None,
            Some(invite_body),
            Some(&format!("guest-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    Ok(())
}

#[tokio::test]
async fn motion_proposals_switch_gates_create_accept_and_worker_claims() -> TestResult {
    let Some(fx) = enter(
        "motion_proposals_switch_gates_create_accept_and_worker_claims",
        "MOTION_PROPOSALS",
    )
    .await?
    else {
        return Ok(());
    };
    assert_me_flag(&fx, &fx.tok_a, "proposals", false).await?;
    assert_me_flag(&fx, &fx.tok_b, "proposals", true).await?;
    let prism_a = fx.create_motion_prism(&fx.tok_a, &scene_multi()).await?;
    let prism_b = fx.create_motion_prism(&fx.tok_b, &scene_multi()).await?;
    let anchor = can_anchor();
    let root_a = fx.add_root(&fx.tok_a, prism_a, &anchor, "A note").await?;
    let root_b = fx.add_root(&fx.tok_b, prism_b, &anchor, "B note").await?;
    let thread = |root: &agents_server::routes_prisms_billing::dto::PrismCommentDto| {
        let placement_revision = root
            .placements
            .iter()
            .find(|placement| placement.version == 1)
            .map_or(1, |placement| placement.placement_revision);
        json!({
            "rootId": root.id,
            "threadRevision": root.revision,
            "placementRevision": placement_revision
        })
    };

    let create_body = json!({"expectedBaseVersion": 1, "threads": [thread(&root_a)]});
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_a}/motion/proposals"),
            Some(&fx.tok_a),
            Some(create_body),
            Some(&format!("proposal-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "motion_disabled");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!(
                "/v1/prisms/{prism_a}/motion/proposals/{}/accept",
                Uuid::now_v7()
            ),
            Some(&fx.tok_a),
            Some(json!({
                "expectedBaseVersion": 1,
                "candidateDigest": "a".repeat(64),
                "resolveRootIds": []
            })),
            Some(&format!("accept-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "motion_disabled");

    // Positive control in B: generate a proposal and accept it into v2.
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op()],
        vec![(root_b.id, "addressed", "Kept it upright.")],
    ))?;
    let (status, created, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_b}/motion/proposals"),
            Some(&fx.tok_b),
            Some(json!({"expectedBaseVersion": 1, "threads": [thread(&root_b)]})),
            Some(&format!("proposal-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let proposal_id_b: Uuid =
        serde_json::from_value(created.get("id").cloned().ok_or("proposal id")?)?;
    let mut ready = Value::Null;
    for _ in 0..250 {
        let (status, value, _) = fx
            .call(
                Method::GET,
                &format!("/v1/prisms/{prism_b}/motion/proposals/{proposal_id_b}"),
                Some(&fx.tok_b),
                None,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        if value.get("state").and_then(Value::as_str) == Some("validating")
            && let Some(digest) = value.get("candidateDigest").and_then(Value::as_str)
        {
            let mut tx = fx.pool.begin_tenant(fx.tenant_b, Some(fx.owner_b)).await?;
            sqlx::query(
                "INSERT INTO prism_motion_proposal_artifacts \
                   (tenant_id, prism_id, proposal_id, state, source_sha256, engine_fingerprint, \
                    attempts, updated_at) \
                 VALUES ($1, $2, $3, 'ready', $4, $5, 1, now()) \
                 ON CONFLICT (tenant_id, prism_id, proposal_id) DO UPDATE SET \
                   state = 'ready', source_sha256 = EXCLUDED.source_sha256, updated_at = now()",
            )
            .bind(fx.tenant_b.as_uuid())
            .bind(prism_b)
            .bind(proposal_id_b)
            .bind(digest)
            .bind(agents_motion::ENGINE_FINGERPRINT)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            continue;
        }
        if !matches!(
            value.get("state").and_then(Value::as_str),
            Some("queued" | "generating" | "validating")
        ) {
            ready = value;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        ready.get("state").and_then(Value::as_str),
        Some("ready"),
        "{ready}"
    );
    let digest = ready
        .get("candidateDigest")
        .and_then(Value::as_str)
        .ok_or("candidate digest")?;
    let (status, accepted, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_b}/motion/proposals/{proposal_id_b}/accept"),
            Some(&fx.tok_b),
            Some(json!({
                "expectedBaseVersion": 1,
                "candidateDigest": digest,
                "resolveRootIds": [root_b.id]
            })),
            Some(&format!("accept-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{accepted}");

    // Reads still work for the disabled tenant: seed a proposal and read it.
    let seeded_id = Uuid::now_v7();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner_a)).await?;
        sqlx::query(
            "INSERT INTO prism_motion_proposals \
               (id, tenant_id, prism_id, base_version, owner_user_id, state, scope, \
                selected_threads_json, context_json, model, expires_at) \
             VALUES ($1, $2, $3, 1, $4, 'ready', 'target_in_scene', '[]'::jsonb, \
                     '{}'::jsonb, 'stub-model', now() + INTERVAL '1 hour')",
        )
        .bind(seeded_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_a)
        .bind(fx.owner_a.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, read, _) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_a}/motion/proposals/{seeded_id}"),
            Some(&fx.tok_a),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{read}");

    // Queued worker proposals are left queued for the disabled tenant, never failed or claimed.
    if let Some(maint) = fx.maint.as_ref() {
        let queued_id = Uuid::now_v7();
        {
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner_a)).await?;
            sqlx::query(
                "INSERT INTO prism_motion_proposals \
                   (id, tenant_id, prism_id, base_version, owner_user_id, state, scope, \
                    selected_threads_json, context_json, model, expires_at, updated_at) \
                 VALUES ($1, $2, $3, 1, $4, 'queued', 'target_in_scene', '[]'::jsonb, \
                         '{}'::jsonb, 'stub-model', now() + INTERVAL '1 hour', \
                         now() - INTERVAL '1 hour')",
            )
            .bind(queued_id)
            .bind(fx.tenant_a.as_uuid())
            .bind(prism_a)
            .bind(fx.owner_a.as_uuid())
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let report =
            sweep_motion_proposals_tenant(maint, &ProposalLlmConfig::default(), fx.tenant_a, 50)
                .await?;
        assert_eq!(report, Default::default());
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner_a)).await?;
        let state: String = sqlx::query_scalar(
            "SELECT state FROM prism_motion_proposals WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(queued_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(state, "queued");

        // Candidate media work pauses for the disabled tenant and resumes for the enabled one.
        let body_text = scene_multi().to_string();
        let digest = "c".repeat(64);
        let paused_id = Uuid::now_v7();
        let active_id = Uuid::now_v7();
        {
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner_a)).await?;
            sqlx::query(
                "INSERT INTO prism_motion_proposals \
                   (id, tenant_id, prism_id, base_version, owner_user_id, state, scope, \
                    selected_threads_json, context_json, operations_json, outcomes_json, \
                    candidate_digest, candidate_body, model, expires_at) \
                 VALUES ($1, $2, $3, 1, $4, 'validating', 'target_in_scene', '[]'::jsonb, \
                         '{}'::jsonb, '[]'::jsonb, '[]'::jsonb, $5, $6, 'stub-model', \
                         now() + INTERVAL '1 hour')",
            )
            .bind(paused_id)
            .bind(fx.tenant_a.as_uuid())
            .bind(prism_a)
            .bind(fx.owner_a.as_uuid())
            .bind(&digest)
            .bind(&body_text)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
            let mut tx = fx.pool.begin_tenant(fx.tenant_b, Some(fx.owner_b)).await?;
            sqlx::query(
                "INSERT INTO prism_motion_proposals \
                   (id, tenant_id, prism_id, base_version, owner_user_id, state, scope, \
                    selected_threads_json, context_json, operations_json, outcomes_json, \
                    candidate_digest, candidate_body, model, expires_at) \
                 VALUES ($1, $2, $3, 2, $4, 'validating', 'target_in_scene', '[]'::jsonb, \
                         '{}'::jsonb, '[]'::jsonb, '[]'::jsonb, $5, $6, 'stub-model', \
                         now() + INTERVAL '1 hour')",
            )
            .bind(active_id)
            .bind(fx.tenant_b.as_uuid())
            .bind(prism_b)
            .bind(fx.owner_b.as_uuid())
            .bind(&digest)
            .bind(&body_text)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let paused =
            agents_worker::motion::sweep_motion_tenant(maint, &fx.storage, fx.tenant_a, 50).await?;
        assert_eq!(paused.proposal_rendered, 0, "{paused:?}");
        assert_eq!(paused.proposal_failed, 0, "{paused:?}");
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner_a)).await?;
        let artifact_rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM prism_motion_proposal_artifacts \
             WHERE tenant_id = $1 AND proposal_id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(paused_id)
        .fetch_one(tx.conn())
        .await?;
        let paused_state: String = sqlx::query_scalar(
            "SELECT state FROM prism_motion_proposals WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(paused_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(
            artifact_rows, 0,
            "paused tenant candidate media was claimed"
        );
        assert_eq!(paused_state, "validating");

        let active =
            agents_worker::motion::sweep_motion_tenant(maint, &fx.storage, fx.tenant_b, 50).await?;
        if active.proposal_rendered != 1 {
            let mut tx = fx.pool.begin_tenant(fx.tenant_b, Some(fx.owner_b)).await?;
            let row: Option<(String, Option<String>)> = sqlx::query_as(
                "SELECT state, error_code FROM prism_motion_proposal_artifacts \
                 WHERE tenant_id = $1 AND proposal_id = $2",
            )
            .bind(fx.tenant_b.as_uuid())
            .bind(active_id)
            .fetch_optional(tx.conn())
            .await?;
            tx.commit().await?;
            return Err(format!("active sweep failed: {active:?} artifact={row:?}").into());
        }
        let mut tx = fx.pool.begin_tenant(fx.tenant_b, Some(fx.owner_b)).await?;
        let active_state: String = sqlx::query_scalar(
            "SELECT state FROM prism_motion_proposals WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant_b.as_uuid())
        .bind(active_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(active_state, "ready");
    }
    Ok(())
}

#[tokio::test]
async fn motion_export_switch_gates_jobs_and_leaves_queued_worker_jobs() -> TestResult {
    let Some(fx) = enter(
        "motion_export_switch_gates_jobs_and_leaves_queued_worker_jobs",
        "MOTION_EXPORT",
    )
    .await?
    else {
        return Ok(());
    };
    assert_me_flag(&fx, &fx.tok_a, "export", false).await?;
    assert_me_flag(&fx, &fx.tok_b, "export", true).await?;
    let scene = scene_multi();
    let prism_a = fx.create_motion_prism(&fx.tok_a, &scene).await?;
    let prism_b = fx.create_motion_prism(&fx.tok_b, &scene).await?;
    let request_body = json!({"format": "mp4", "profile": "proof720"});

    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_a}/versions/1/exports"),
            Some(&fx.tok_a),
            Some(request_body.clone()),
            Some(&format!("export-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "motion_disabled");
    let (status, created, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_b}/versions/1/exports"),
            Some(&fx.tok_b),
            Some(request_body),
            Some(&format!("export-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_b: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;

    // Reads still work for the disabled tenant: finished export list, read and download.
    let (content_sha, build_key): (String, String) = {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner_a)).await?;
        let (body, content_sha, design_snapshot): (String, String, Option<Value>) = sqlx::query_as(
            "SELECT body_content, content_sha256, design_snapshot_json \
             FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_a)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        let parsed = agents_motion::validate_scene(
            body.as_bytes(),
            agents_motion::ValidateOptions { max_schema: 2 },
        )?;
        let build_key = agents_prism::scene_build_key(
            &parsed,
            body.as_bytes(),
            &std::collections::BTreeMap::new(),
            design_snapshot.as_ref(),
        );
        (content_sha, build_key)
    };
    let finished = Uuid::now_v7();
    let output = b"verified-mp4".to_vec();
    let output_sha = sha256_hex(&output);
    let key = agents_prism::motion_export_object_key(
        &fx.tenant_a.as_uuid().to_string(),
        &finished.to_string(),
        &output_sha,
    );
    fx.storage
        .put(&key, &output, "video/mp4")
        .await
        .map_err(|_| "store output")?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner_a)).await?;
        sqlx::query(
            "INSERT INTO prism_motion_exports \
               (id, tenant_id, prism_id, version, requester_user_id, request_id, format, profile, \
                audio_config, manifest_sha256, build_key, engine_fingerprint, status, attempts, \
                total_frames, completed_frames, output_object_key, output_sha256, output_bytes, \
                output_duration_ms, expires_at, created_at, updated_at, completed_at) \
             VALUES ($1, $2, $3, 1, $4, 'req', 'mp4', 'proof720', 'none', $5, $6, $7, \
                     'succeeded', 1, 180, 180, $8, $9, $10, 6000, now() + INTERVAL '1 day', \
                     now(), now(), now())",
        )
        .bind(finished)
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_a)
        .bind(fx.owner_a.as_uuid())
        .bind(&content_sha)
        .bind(&build_key)
        .bind(agents_motion::ENGINE_FINGERPRINT)
        .bind(&key)
        .bind(&output_sha)
        .bind(i64::try_from(output.len())?)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_motion_export_requests \
               (tenant_id, prism_id, export_id, requester_user_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_a)
        .bind(finished)
        .bind(fx.owner_a.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, list, _) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_a}/exports"),
            Some(&fx.tok_a),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{list}");
    let (status, read, _) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_a}/exports/{finished}"),
            Some(&fx.tok_a),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{read}");
    let (status, bytes) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_a}/exports/{finished}/download"),
            &fx.tok_a,
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, output);

    // Worker stops claiming queued exports for the disabled tenant; B is claimed (control).
    if let Some(maint) = fx.maint.as_ref() {
        let queued_a = Uuid::now_v7();
        {
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner_a)).await?;
            sqlx::query(
                "INSERT INTO prism_motion_exports \
                   (id, tenant_id, prism_id, version, requester_user_id, request_id, format, \
                    profile, audio_config, manifest_sha256, build_key, engine_fingerprint, \
                    status, attempts, total_frames) \
                 VALUES ($1, $2, $3, 1, $4, 'req', 'mp4', 'delivery1080', 'none', $5, $6, $7, \
                         'queued', 0, 180)",
            )
            .bind(queued_a)
            .bind(fx.tenant_a.as_uuid())
            .bind(prism_a)
            .bind(fx.owner_a.as_uuid())
            .bind(&content_sha)
            .bind(&build_key)
            .bind(agents_motion::ENGINE_FINGERPRINT)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let claimed_a = agents_worker::motion::claim_motion_export(maint, fx.tenant_a).await?;
        assert_eq!(claimed_a.map(|claim: MotionExportClaim| claim.id), None);
        {
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, None).await?;
            let status_a: String = sqlx::query_scalar(
                "SELECT status FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
            )
            .bind(fx.tenant_a.as_uuid())
            .bind(queued_a)
            .fetch_one(tx.conn())
            .await?;
            tx.commit().await?;
            assert_eq!(status_a, "queued");
        }
        let claimed_b = agents_worker::motion::claim_motion_export(maint, fx.tenant_b).await?;
        assert_eq!(claimed_b.map(|claim| claim.id), Some(job_b));
    }
    Ok(())
}

async fn seed_controls_prism(
    fx: &Fx,
    tenant: agents_kernel::TenantId,
    owner: agents_kernel::UserId,
    body: &Value,
) -> crate::motion_controls_support::TestResult<Uuid> {
    let prism_id = Uuid::now_v7();
    let body_text = body.to_string();
    let content_sha = sha256_hex(body_text.as_bytes());
    let mut tx = fx.pool.begin_tenant(tenant, Some(owner)).await?;
    sqlx::query(
        "INSERT INTO prisms \
           (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
         VALUES ($1, $2, $3, 'motion', 'Controls Film', 1, now(), now())",
    )
    .bind(prism_id)
    .bind(tenant.as_uuid())
    .bind(owner.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO prism_versions \
           (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, \
            design_snapshot_json, entry_file, language, saved_by_person, validation_status, origin) \
         VALUES ($1, $2, $3, 1, $4, $5, $6, NULL, 'motion.json', NULL, true, 'ok', 'person')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(format!(
        "tenants/{tenant}/prisms/{prism_id}/versions/1/manifest.json"
    ))
    .bind(&content_sha)
    .bind(&body_text)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO resource_grants \
           (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
         VALUES ($1, $2, 'prism', $3, 'user', $4, 'admin')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(owner.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    crate::motion_export_fixture::seed_ready_source_artifact(&fx.pool, tenant, owner, prism_id, 1)
        .await?;
    Ok(prism_id)
}

#[tokio::test]
async fn motion_authoring_switch_gates_raw_operations_duplicate_storyboard_put_and_bases()
-> TestResult<()> {
    let Some(fx) = enter(
        "motion_authoring_switch_gates_raw_operations_duplicate_storyboard_put_and_bases",
        "MOTION_AUTHORING",
    )
    .await?
    else {
        return Ok(());
    };
    let scene = scene_multi();
    let scene_text = scene.to_string();
    let prism_a = seed_controls_prism(&fx, fx.tenant_a, fx.owner_a, &scene).await?;
    let prism_b = seed_controls_prism(&fx, fx.tenant_b, fx.owner_b, &scene).await?;
    let (chat_a, board_a) = fx.seed_storyboard(fx.tenant_a, fx.owner_a).await?;
    let (chat_b, board_b) = fx.seed_storyboard(fx.tenant_b, fx.owner_b).await?;

    // Storyboard PUT is gated for tenant A and accepted for tenant B.
    let board_body = json!({
        "expectedRevision": 1,
        "title": "Edited storyboard",
        "shots": [{
            "id": "reveal", "copy": "Edited copy.", "durationFrames": 90,
            "assetRefs": [], "notes": "edited"
        }],
        "audio": {"choice": "none", "fileId": null, "title": null, "license": null},
        "assumptions": []
    });
    let (status, value, _) = fx
        .call(
            Method::PUT,
            &format!("/v1/chats/{chat_a}/motion/storyboards/{board_a}"),
            Some(&fx.tok_a),
            Some(board_body.clone()),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "motion_disabled");
    let (status, value, _) = fx
        .call(
            Method::PUT,
            &format!("/v1/chats/{chat_b}/motion/storyboards/{board_b}"),
            Some(&fx.tok_b),
            Some(board_body),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value.get("revision").and_then(Value::as_i64), Some(2));

    // Raw version append: A is disabled and writes nothing; B writes v2.
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_a}/versions"),
            Some(&fx.tok_a),
            Some(json!({"expectedBaseVersion": 1, "bodyContent": scene_text})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "motion_disabled");
    let (status, value, _) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_a}"),
            Some(&fx.tok_a),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value
            .get("versions")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_b}/versions"),
            Some(&fx.tok_b),
            Some(json!({"expectedBaseVersion": 1, "bodyContent": scene_text})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value.get("version").and_then(Value::as_i64), Some(2));

    // Direct operations: A disabled; B writes v3 from the current base.
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_a}/versions"),
            Some(&fx.tok_a),
            Some(json!({"expectedBaseVersion": 1, "operations": [rotation_op()]})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "motion_disabled");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_b}/versions"),
            Some(&fx.tok_b),
            Some(json!({"expectedBaseVersion": 2, "operations": [rotation_op()]})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value.get("version").and_then(Value::as_i64), Some(3));

    // Omitted and stale bases are typed failures and leave the head unchanged.
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_b}/versions"),
            Some(&fx.tok_b),
            Some(json!({"bodyContent": scene_text})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "invalid_request");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_b}/versions"),
            Some(&fx.tok_b),
            Some(json!({"expectedBaseVersion": 1, "bodyContent": scene_text})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(error_code(&value), "prism_conflict");
    assert_eq!(
        value
            .pointer("/error/details/latestVersion")
            .and_then(Value::as_i64),
        Some(3)
    );
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_b}/versions"),
            Some(&fx.tok_b),
            Some(json!({"expectedBaseVersion": 2, "operations": [rotation_op()]})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(error_code(&value), "prism_conflict");
    assert_eq!(
        value
            .pointer("/error/details/latestVersion")
            .and_then(Value::as_i64),
        Some(3)
    );

    // Duplicate is a Motion writer too: A disabled, B succeeds.
    let before_b = fx.motion_prism_count(fx.tenant_b).await?;
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_a}/duplicate"),
            Some(&fx.tok_a),
            Some(json!({})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "motion_disabled");
    let (status, value, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_b}/duplicate"),
            Some(&fx.tok_b),
            Some(json!({})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(fx.motion_prism_count(fx.tenant_b).await?, before_b + 1);
    Ok(())
}

async fn enter_pilot_policy_case(
    test_name: &str,
    mode: &str,
    tenant_a: Uuid,
    tenant_b: Uuid,
) -> TestResult<Option<Fx>> {
    if std::env::var("MOTION_PILOT_POLICY_CHILD").ok().as_deref() == Some(test_name) {
        return Ok(Some(Fx::from_env().await?));
    }
    if crate::common::pg_urls().is_none() {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(None);
    }
    let renderer_dir =
        std::env::temp_dir().join(format!("motion-policy-render-{}", Uuid::now_v7()));
    let renderer = crate::common::fake_motion_renderer(&renderer_dir)?;
    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command
        .args([test_name, "--nocapture"])
        .env("MOTION_PILOT_POLICY_CHILD", test_name)
        .env("MOTION_PILOT_POLICY_MODE", mode)
        .env("MOTION_TEST_TENANT_A", tenant_a.to_string())
        .env("MOTION_TEST_TENANT_B", tenant_b.to_string())
        .env("MOTION_RENDER_BIN", &renderer)
        .env("MOTION_RENDER_SKIP_SELFTEST", "1")
        .env("MOTION_RENDER_TIMEOUT_MS", "30000");
    let vars = [
        "MOTION_AUTHORING",
        "MOTION_REVIEW",
        "MOTION_PROPOSALS",
        "MOTION_EXPORT",
    ];
    match mode {
        "unset" => {
            for key in vars {
                command.env_remove(key);
            }
        }
        "blank" => {
            for key in vars {
                command.env(key, "");
            }
        }
        "malformed" => {
            for key in vars {
                command.env(key, "not-a-list");
            }
        }
        "unlisted" => {
            let other = Uuid::now_v7().to_string();
            for key in vars {
                command.env(key, &other);
            }
        }
        "on" => {
            for key in vars {
                command.env(key, "on");
            }
        }
        "listed" => {
            for key in vars {
                command.env(key, tenant_b.to_string());
            }
        }
        _ => return Err(format!("unknown pilot policy mode {mode}").into()),
    }
    let output = command.output().await?;
    let _ = std::fs::remove_dir_all(&renderer_dir);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "motion policy child {mode} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(None)
}

async fn motion_flags(fx: &Fx, token: &str) -> TestResult<(bool, bool, bool, bool)> {
    let (status, value, _) = fx
        .call(Method::GET, "/v1/me", Some(token), None, None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let flag = |field: &str| {
        value
            .pointer(&format!("/motion/{field}"))
            .and_then(Value::as_bool)
            .unwrap_or(true)
    };
    Ok((
        flag("authoring"),
        flag("review"),
        flag("proposals"),
        flag("export"),
    ))
}

#[tokio::test]
async fn pilot_denies_unconfigured_work() -> TestResult<()> {
    const NAME: &str = "pilot_denies_unconfigured_work";
    if std::env::var("MOTION_PILOT_POLICY_CHILD").ok().as_deref() == Some(NAME) {
        let mode = std::env::var("MOTION_PILOT_POLICY_MODE")?;
        let fx = Fx::from_env().await?;
        let allowed_a = matches!(mode.as_str(), "on");
        let allowed_b = matches!(mode.as_str(), "on" | "listed");
        assert_eq!(
            motion_flags(&fx, &fx.tok_a).await?,
            (allowed_a, allowed_a, allowed_a, allowed_a),
            "tenant A flags for {mode}"
        );
        assert_eq!(
            motion_flags(&fx, &fx.tok_b).await?,
            (allowed_b, allowed_b, allowed_b, allowed_b),
            "tenant B flags for {mode}"
        );

        if !allowed_a {
            let (status, value, _) = fx
                .call(
                    Method::POST,
                    "/v1/prisms",
                    Some(&fx.tok_a),
                    Some(json!({
                        "kind": "motion",
                        "title": "Denied A",
                        "entryFile": "motion.json",
                        "bodyContent": scene_multi().to_string(),
                        "files": []
                    })),
                    Some(&format!("deny-a-{}", Uuid::now_v7())),
                )
                .await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{mode}: {value}");
            assert_eq!(error_code(&value), "motion_disabled");
        }
        if !allowed_b {
            let (status, value, _) = fx
                .call(
                    Method::POST,
                    "/v1/prisms",
                    Some(&fx.tok_b),
                    Some(json!({
                        "kind": "motion",
                        "title": "Denied B",
                        "entryFile": "motion.json",
                        "bodyContent": scene_multi().to_string(),
                        "files": []
                    })),
                    Some(&format!("deny-b-{}", Uuid::now_v7())),
                )
                .await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{mode}: {value}");
            assert_eq!(error_code(&value), "motion_disabled");
        }

        if !allowed_a && !allowed_b {
            // Existing reads, cancellation and cleanup work with unconfigured switches.
            let prism_a = seed_controls_prism(&fx, fx.tenant_a, fx.owner_a, &scene_multi()).await?;
            let (status, read, _) = fx
                .call(
                    Method::GET,
                    &format!("/v1/prisms/{prism_a}"),
                    Some(&fx.tok_a),
                    None,
                    None,
                )
                .await?;
            assert_eq!(status, StatusCode::OK, "{mode}: {read}");

            let queued_proposal = Uuid::now_v7();
            {
                let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner_a)).await?;
                sqlx::query(
                    "INSERT INTO prism_motion_proposals \
                       (id, tenant_id, prism_id, base_version, owner_user_id, state, scope, \
                        selected_threads_json, context_json, model, expires_at, updated_at) \
                     VALUES ($1, $2, $3, 1, $4, 'queued', 'target_in_scene', '[]'::jsonb, \
                             '{}'::jsonb, 'stub-model', now() + INTERVAL '1 hour', \
                             now() - INTERVAL '1 hour')",
                )
                .bind(queued_proposal)
                .bind(fx.tenant_a.as_uuid())
                .bind(prism_a)
                .bind(fx.owner_a.as_uuid())
                .execute(tx.conn())
                .await?;
                tx.commit().await?;
            }
            let sweep_pool = fx.maint.as_ref().unwrap_or(&fx.pool);
            let report = sweep_motion_proposals_tenant(
                sweep_pool,
                &ProposalLlmConfig::default(),
                fx.tenant_a,
                50,
            )
            .await?;
            assert_eq!(report, Default::default(), "{mode}: {report:?}");
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner_a)).await?;
            let state: String = sqlx::query_scalar(
                "SELECT state FROM prism_motion_proposals WHERE tenant_id = $1 AND id = $2",
            )
            .bind(fx.tenant_a.as_uuid())
            .bind(queued_proposal)
            .fetch_one(tx.conn())
            .await?;
            tx.commit().await?;
            assert_eq!(state, "queued", "{mode}: unconfigured worker claimed work");

            let export_id = Uuid::now_v7();
            {
                let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner_a)).await?;
                sqlx::query(
                    "INSERT INTO prism_motion_exports \
                       (id, tenant_id, prism_id, version, requester_user_id, request_id, format, \
                        profile, audio_config, manifest_sha256, build_key, engine_fingerprint, \
                        status, attempts, total_frames) \
                     VALUES ($1, $2, $3, 1, $4, 'req', 'mp4', 'proof720', 'none', $5, \
                             'build', $6, 'queued', 0, 180)",
                )
                .bind(export_id)
                .bind(fx.tenant_a.as_uuid())
                .bind(prism_a)
                .bind(fx.owner_a.as_uuid())
                .bind(sha256_hex(scene_multi().to_string().as_bytes()))
                .bind(agents_motion::ENGINE_FINGERPRINT)
                .execute(tx.conn())
                .await?;
                sqlx::query(
                    "INSERT INTO prism_motion_export_requests \
                       (tenant_id, prism_id, export_id, requester_user_id) \
                     VALUES ($1, $2, $3, $4)",
                )
                .bind(fx.tenant_a.as_uuid())
                .bind(prism_a)
                .bind(export_id)
                .bind(fx.owner_a.as_uuid())
                .execute(tx.conn())
                .await?;
                tx.commit().await?;
            }
            let (status, value, _) = fx
                .call(
                    Method::DELETE,
                    &format!("/v1/prisms/{prism_a}/exports/{export_id}"),
                    Some(&fx.tok_a),
                    None,
                    None,
                )
                .await?;
            assert_eq!(status, StatusCode::NO_CONTENT, "{mode}: {value}");
            let mut tx = fx.pool.begin_tenant(fx.tenant_a, None).await?;
            let export_status: String = sqlx::query_scalar(
                "SELECT status FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
            )
            .bind(fx.tenant_a.as_uuid())
            .bind(export_id)
            .fetch_one(tx.conn())
            .await?;
            tx.commit().await?;
            assert_eq!(export_status, "cancelled", "{mode}: cancel blocked");

            let cleanup_id = Uuid::now_v7();
            {
                let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner_a)).await?;
                sqlx::query(
                    "INSERT INTO prism_motion_exports \
                       (id, tenant_id, prism_id, version, requester_user_id, request_id, format, \
                        profile, audio_config, manifest_sha256, build_key, engine_fingerprint, \
                        status, attempts, total_frames, output_object_key, output_sha256, \
                        output_bytes, output_duration_ms, output_expired_at, expires_at, \
                        completed_at) \
                     VALUES ($1, $2, $3, 1, $4, 'req', 'mp4', 'proof720', 'none', $5, \
                             'build', $6, 'succeeded', 1, 180, 'tenants/cleanup/key.mp4', $7, \
                             10, 1000, NULL, now() - INTERVAL '1 hour', now())",
                )
                .bind(cleanup_id)
                .bind(fx.tenant_a.as_uuid())
                .bind(prism_a)
                .bind(fx.owner_a.as_uuid())
                .bind(sha256_hex(scene_multi().to_string().as_bytes()))
                .bind(agents_motion::ENGINE_FINGERPRINT)
                .bind("a".repeat(64))
                .execute(tx.conn())
                .await?;
                tx.commit().await?;
            }
            let cleanup = agents_worker::motion::sweep_motion_export_cleanup_tenant(
                sweep_pool,
                fx.tenant_a,
                50,
            )
            .await?;
            assert!(cleanup.expired >= 1, "{mode}: cleanup blocked {cleanup:?}");
        }

        if allowed_a {
            let prism = fx.create_motion_prism(&fx.tok_a, &scene_multi()).await?;
            let _ = fx
                .add_root(&fx.tok_a, prism, &can_anchor(), "Allowed A")
                .await?;
        }
        if allowed_b {
            let prism = fx.create_motion_prism(&fx.tok_b, &scene_multi()).await?;
            let _ = fx
                .add_root(&fx.tok_b, prism, &can_anchor(), "Allowed B")
                .await?;
        }
        return Ok(());
    }

    for mode in ["unset", "blank", "malformed", "unlisted", "listed", "on"] {
        let tenant_a = Uuid::now_v7();
        let tenant_b = Uuid::now_v7();
        if enter_pilot_policy_case(NAME, mode, tenant_a, tenant_b)
            .await?
            .is_some()
        {
            return Ok(());
        }
    }
    Ok(())
}
