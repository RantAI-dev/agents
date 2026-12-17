//! Motion re-audit replay ordering: authorized replay survives pause but not revocation, and
//! concurrent identical requests produce one row and at most one side effect.
use crate::motion_proposal_support::*;

use std::error::Error;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::sync::Barrier;
use tower::ServiceExt;
use uuid::Uuid;

fn rotation_op(scene_id: &str, layer_id: &str, value: f64) -> Value {
    json!({
        "op": "replaceKeys",
        "sceneId": scene_id,
        "layerId": layer_id,
        "property": "rotation",
        "keys": [{"frame": 0, "value": value, "ease": "hold"}]
    })
}

type TestFut<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

async fn join_all<'a, T>(mut futures: Vec<TestFut<'a, T>>) -> Vec<T> {
    let mut outputs: Vec<Option<T>> = (0..futures.len()).map(|_| None).collect();
    poll_fn(|cx| {
        let mut pending = false;
        for (index, future) in futures.iter_mut().enumerate() {
            if outputs.get(index).is_some_and(Option::is_some) {
                continue;
            }
            match future.as_mut().poll(cx) {
                Poll::Ready(value) => {
                    if let Some(slot) = outputs.get_mut(index) {
                        *slot = Some(value);
                    }
                }
                Poll::Pending => pending = true,
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(outputs.iter_mut().filter_map(Option::take).collect())
        }
    })
    .await
}

async fn motion_prism_count(fx: &Fx) -> Result<i64, Box<dyn Error>> {
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM prisms WHERE tenant_id = $1 AND kind = 'motion'")
            .bind(fx.tenant_a.as_uuid())
            .fetch_one(tx.conn())
            .await?;
    tx.commit().await?;
    Ok(count)
}

async fn seed_draft_storyboard(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
) -> Result<(Uuid, Uuid), Box<dyn Error>> {
    let chat_id = Uuid::now_v7();
    let message_id = Uuid::now_v7();
    let storyboard_id = Uuid::now_v7();
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    sqlx::query(
        "INSERT INTO chat_sessions (id, tenant_id, user_id, title) \
         VALUES ($1, $2, $3, 'Reaudit draft')",
    )
    .bind(chat_id)
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content) \
         VALUES ($1, $2, $3, 1, 'assistant', '\"\"'::jsonb)",
    )
    .bind(message_id)
    .bind(tenant.as_uuid())
    .bind(chat_id)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO prism_motion_storyboards \
           (id, tenant_id, chat_id, message_id, ordinal, owner_user_id, title, shots_json, \
            audio_json, assumptions_json, model) \
         VALUES ($1, $2, $3, $4, 0, $5, 'Reaudit draft', $6, $7, '[]'::jsonb, 'stub-model')",
    )
    .bind(storyboard_id)
    .bind(tenant.as_uuid())
    .bind(chat_id)
    .bind(message_id)
    .bind(user.as_uuid())
    .bind(json!([{
        "id": "reveal", "copy": "Bright by nature.", "durationFrames": 90,
        "assetRefs": [], "notes": "opening"
    }]))
    .bind(json!({"choice": "none", "fileId": null, "title": null, "license": null}))
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok((chat_id, storyboard_id))
}

async fn child_call(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<&Value>,
    idem: Option<&str>,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(key) = idem {
        builder = builder.header("Idempotency-Key", key);
    }
    let bytes = body
        .map(serde_json::to_vec)
        .transpose()?
        .unwrap_or_default();
    let response = app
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

fn state_str<'a>(state: &'a Value, path: &str) -> Result<&'a str, Box<dyn Error>> {
    state
        .pointer(path)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing state {path}").into())
}

fn state_uuid(state: &Value, path: &str) -> Result<Uuid, Box<dyn Error>> {
    Ok(Uuid::parse_str(state_str(state, path)?)?)
}

fn state_body(state: &Value, path: &str) -> Result<Value, Box<dyn Error>> {
    state
        .pointer(path)
        .cloned()
        .ok_or_else(|| format!("missing state {path}").into())
}

async fn run_replay_child() -> Result<(), Box<dyn Error>> {
    let state: Value = serde_json::from_str(&std::fs::read_to_string(std::env::var(
        "REAUDIT_REPLAY_STATE",
    )?)?)?;
    let db_url = std::env::var("DATABASE_URL")?;
    let pool = DbPool::connect(&db_url, 16).await?;
    let tenant = TenantId::from_uuid(state_uuid(&state, "/tenant_a")?);
    let owner = UserId::from_uuid(state_uuid(&state, "/owner")?);
    let app_state = AppState {
        db: Some(pool.clone()),
        ..AppState::default()
    };
    let (app, _) = build_router_and_openapi(app_state);
    let owner_token = state_str(&state, "/tokens/owner")?;
    let viewer_token = state_str(&state, "/tokens/viewer")?;

    // Creation: replay before switch; fresh refused; changed payload conflicts; workspace feature
    // revocation denies cached content.
    {
        let key = state_str(&state, "/creation/key")?;
        let body = state_body(&state, "/creation/body")?;
        let prism = state_uuid(&state, "/creation/prism_id")?;
        let (status, value) = child_call(
            &app,
            Method::POST,
            "/v1/prisms",
            Some(viewer_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(prism.to_string().as_str())
        );
        let fresh = format!("fresh-{}", Uuid::now_v7());
        let (status, value) = child_call(
            &app,
            Method::POST,
            "/v1/prisms",
            Some(viewer_token),
            Some(&body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let mut changed = body.clone();
        if let Some(map) = changed.as_object_mut() {
            map.insert("title".to_owned(), json!("Changed payload"));
        }
        let (status, value) = child_call(
            &app,
            Method::POST,
            "/v1/prisms",
            Some(viewer_token),
            Some(&changed),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "INSERT INTO tenant_feature_policies \
               (tenant_id, allow_member_prisms_page, updated_at) \
             VALUES ($1, false, now()) \
             ON CONFLICT (tenant_id) DO UPDATE SET \
               allow_member_prisms_page = false, updated_at = now()",
        )
        .bind(tenant.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            &app,
            Method::POST,
            "/v1/prisms",
            Some(viewer_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "permission_denied");
        assert!(
            value.get("id").is_none(),
            "revoked feature returned cached identity"
        );
    }

    // Draft: replay before revision and switch; fresh refused; changed payload conflicts; deleted
    // chat returns no cached content.
    {
        let key = state_str(&state, "/draft/key")?;
        let body = state_body(&state, "/draft/body")?;
        let path = state_str(&state, "/draft/path")?;
        let chat = state_uuid(&state, "/draft/chat_id")?;
        let storyboard = state_uuid(&state, "/draft/storyboard_id")?;
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "UPDATE prism_motion_storyboards SET revision = revision + 1 \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant.as_uuid())
        .bind(storyboard)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(storyboard.to_string().as_str())
        );
        let fresh = format!("fresh-{}", Uuid::now_v7());
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let changed = json!({"expectedRevision": 999});
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&changed),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "UPDATE chat_sessions SET deleted_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant.as_uuid())
        .bind(chat)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    }

    // Member review: replay survives advanced root revision and pause; fresh refused; changed
    // payload conflicts; revoked grant returns no cached content.
    {
        let prism = state_uuid(&state, "/member/prism_id")?;
        let root_key = state_str(&state, "/member/root_key")?;
        let root_body = state_body(&state, "/member/root_body")?;
        let root_id = state_uuid(&state, "/member/root_id")?;
        let reply_key = state_str(&state, "/member/reply_key")?;
        let reply_body = state_body(&state, "/member/reply_body")?;
        let reply_id = state_uuid(&state, "/member/reply_id")?;
        let path = format!("/v1/prisms/{prism}/comments");
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "UPDATE prism_comments SET revision = revision + 1 \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
        )
        .bind(tenant.as_uuid())
        .bind(prism)
        .bind(root_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            &app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&root_body),
            Some(root_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(root_id.to_string().as_str())
        );
        let (status, value) = child_call(
            &app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&reply_body),
            Some(reply_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(reply_id.to_string().as_str())
        );
        let fresh = format!("fresh-{}", Uuid::now_v7());
        let (status, value) = child_call(
            &app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&root_body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let (status, value) = child_call(
            &app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&reply_body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let mut changed_root = root_body.clone();
        if let Some(map) = changed_root.as_object_mut() {
            map.insert("body".to_owned(), json!("changed root"));
        }
        let (status, value) = child_call(
            &app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&changed_root),
            Some(root_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");
        let mut changed_reply = reply_body.clone();
        if let Some(map) = changed_reply.as_object_mut() {
            map.insert("body".to_owned(), json!("changed reply"));
        }
        let (status, value) = child_call(
            &app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&changed_reply),
            Some(reply_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "DELETE FROM resource_grants \
             WHERE tenant_id = $1 AND resource_kind = 'prism' AND resource_id = $2",
        )
        .bind(tenant.as_uuid())
        .bind(prism)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            &app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&root_body),
            Some(root_key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
        let (status, value) = child_call(
            &app,
            Method::POST,
            &path,
            Some(owner_token),
            Some(&reply_body),
            Some(reply_key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    }

    // Invite review: replay survives pause; fresh refused; changed payload conflicts; revoked
    // invite returns no cached content.
    {
        let prism = state_uuid(&state, "/invite/prism_id")?;
        let path = state_str(&state, "/invite/path")?;
        let root_key = state_str(&state, "/invite/root_key")?;
        let root_body = state_body(&state, "/invite/root_body")?;
        let root_id = state_uuid(&state, "/invite/root_id")?;
        let reply_key = state_str(&state, "/invite/reply_key")?;
        let reply_body = state_body(&state, "/invite/reply_body")?;
        let reply_id = state_uuid(&state, "/invite/reply_id")?;
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            None,
            Some(&root_body),
            Some(root_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(root_id.to_string().as_str())
        );
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            None,
            Some(&reply_body),
            Some(reply_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(reply_id.to_string().as_str())
        );
        let fresh = format!("fresh-{}", Uuid::now_v7());
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            None,
            Some(&root_body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            None,
            Some(&reply_body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let mut changed_root = root_body.clone();
        if let Some(map) = changed_root.as_object_mut() {
            map.insert("body".to_owned(), json!("changed guest root"));
        }
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            None,
            Some(&changed_root),
            Some(root_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");
        let mut changed_reply = reply_body.clone();
        if let Some(map) = changed_reply.as_object_mut() {
            map.insert("body".to_owned(), json!("changed guest reply"));
        }
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            None,
            Some(&changed_reply),
            Some(reply_key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "UPDATE prism_email_invites SET status = 'revoked', updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2",
        )
        .bind(tenant.as_uuid())
        .bind(prism)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            None,
            Some(&root_body),
            Some(root_key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            None,
            Some(&reply_body),
            Some(reply_key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    }

    // Proposal creation: replay survives pause and advanced head; fresh refused; changed payload
    // conflicts; revoked grant returns no cached content.
    {
        let prism = state_uuid(&state, "/proposal_create/prism_id")?;
        let path = state_str(&state, "/proposal_create/path")?;
        let key = state_str(&state, "/proposal_create/key")?;
        let body = state_body(&state, "/proposal_create/body")?;
        let proposal = state_uuid(&state, "/proposal_create/proposal_id")?;
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(proposal.to_string().as_str())
        );
        let fresh = format!("fresh-{}", Uuid::now_v7());
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let mut changed = body.clone();
        if let Some(map) = changed.as_object_mut() {
            map.insert("instruction".to_owned(), json!("Changed instruction"));
        }
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&changed),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query(
            "DELETE FROM resource_grants \
             WHERE tenant_id = $1 AND resource_kind = 'prism' AND resource_id = $2",
        )
        .bind(tenant.as_uuid())
        .bind(prism)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    }

    // Acceptance: replay survives pause and advanced head; fresh refused; changed payload
    // conflicts; deleted target returns no cached content.
    {
        let prism = state_uuid(&state, "/proposal_accept/prism_id")?;
        let path = state_str(&state, "/proposal_accept/path")?;
        let key = state_str(&state, "/proposal_accept/key")?;
        let body = state_body(&state, "/proposal_accept/body")?;
        let version_id = state_uuid(&state, "/proposal_accept/version_id")?;
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        assert_eq!(value.get("version").and_then(Value::as_i64), Some(2));
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(version_id.to_string().as_str())
        );
        let fresh = format!("fresh-{}", Uuid::now_v7());
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&body),
            Some(&fresh),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(error_code(&value), "motion_disabled");
        let mut changed = body.clone();
        if let Some(map) = changed.as_object_mut() {
            map.insert("resolveRootIds".to_owned(), json!([]));
        }
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&changed),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{value}");
        assert_eq!(error_code(&value), "idempotency_conflict");
        let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
        sqlx::query("UPDATE prisms SET deleted_at = now() WHERE tenant_id = $1 AND id = $2")
            .bind(tenant.as_uuid())
            .bind(prism)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
        let (status, value) = child_call(
            &app,
            Method::POST,
            path,
            Some(owner_token),
            Some(&body),
            Some(key),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    }
    Ok(())
}

#[tokio::test]
async fn authorized_replay_survives_pause_but_not_revocation() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "authorized_replay_survives_pause_but_not_revocation";
    if std::env::var("REAUDIT_REPLAY_CHILD").ok().as_deref() == Some(NAME) {
        return run_replay_child().await;
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };

    // Creation concurrency: identical keyed requests create one Prism and one identity.
    let creation_body = json!({
        "kind": "motion",
        "title": "Reaudit replay create",
        "entryFile": "motion.json",
        "bodyContent": scene_multi().to_string(),
        "files": [],
    });
    let creation_key = format!("create-{}", Uuid::now_v7());
    let before_prisms = motion_prism_count(&fx).await?;
    let barrier = Arc::new(Barrier::new(4));
    let mut creation_futures: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> = Vec::new();
    for _ in 0..4 {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        let body = creation_body.clone();
        let key = creation_key.clone();
        creation_futures.push(Box::pin(async move {
            barrier.wait().await;
            fx_ref
                .call(
                    Method::POST,
                    "/v1/prisms",
                    Some(&fx_ref.tok_viewer),
                    Some(body),
                    Some(&key),
                )
                .await
        }));
    }
    let creation_results = join_all(creation_futures).await;
    let mut creation_ids = std::collections::BTreeSet::new();
    for result in creation_results {
        let (status, value) = result?;
        assert_eq!(status, StatusCode::OK, "{value}");
        creation_ids.insert(
            value
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        );
    }
    assert_eq!(
        creation_ids.len(),
        1,
        "creation replay produced multiple identities"
    );
    let creation_prism = Uuid::parse_str(
        creation_ids
            .iter()
            .next()
            .map(String::as_str)
            .ok_or("missing created id")?,
    )?;
    assert_eq!(
        motion_prism_count(&fx).await?,
        before_prisms + 1,
        "creation side effect count"
    );

    // Draft concurrency: same key claims one build and replays one response.
    let (draft_chat, draft_storyboard) =
        seed_draft_storyboard(&fx.pool, fx.tenant_a, fx.owner).await?;
    let draft_path = format!("/v1/chats/{draft_chat}/motion/storyboards/{draft_storyboard}/draft");
    let draft_body = json!({"expectedRevision": 1});
    let draft_key = format!("draft-{}", Uuid::now_v7());
    let captured_before = fx.stub.bodies().len();
    fx.stub.enqueue(&scene_multi().to_string())?;
    let barrier = Arc::new(Barrier::new(4));
    let mut draft_futures: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> = Vec::new();
    for _ in 0..4 {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        let path = draft_path.clone();
        let body = draft_body.clone();
        let key = draft_key.clone();
        draft_futures.push(Box::pin(async move {
            barrier.wait().await;
            fx_ref
                .call(
                    Method::POST,
                    &path,
                    Some(&fx_ref.tok_owner),
                    Some(body),
                    Some(&key),
                )
                .await
        }));
    }
    let draft_results = join_all(draft_futures).await;
    let mut draft_ids = std::collections::BTreeSet::new();
    for result in draft_results {
        let (status, value) = result?;
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
        draft_ids.insert(
            value
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        );
    }
    assert_eq!(draft_ids.len(), 1);
    fx.stub.wait_captured(captured_before + 1).await?;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        fx.stub.bodies().len(),
        captured_before + 1,
        "draft concurrency called the model more than once"
    );

    // Member review replay state plus concurrency on a second root.
    let member_prism = fx.create_motion_prism(&scene_multi()).await?;
    let member_root_key = format!("root-{}", Uuid::now_v7());
    let member_root_body = comment_body(&can_anchor(), "Replay root");
    let (status, member_root_value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{member_prism}/comments"),
            Some(&fx.tok_owner),
            Some(member_root_body.clone()),
            Some(&member_root_key),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{member_root_value}");
    let member_root: agents_server::routes_prisms_billing::dto::PrismCommentDto =
        serde_json::from_value(member_root_value.clone())?;
    let member_reply_key = format!("reply-{}", Uuid::now_v7());
    let member_reply_body = json!({
        "body": "A reply",
        "parentId": member_root.id,
        "version": 1,
        "anchorKind": "motion",
        "anchor": member_root.anchor,
    });
    let (status, member_reply) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{member_prism}/comments"),
            Some(&fx.tok_owner),
            Some(member_reply_body.clone()),
            Some(&member_reply_key),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{member_reply}");
    let concurrent_root_key = format!("root-{}", Uuid::now_v7());
    let concurrent_root_body = comment_body(&can_anchor(), "Concurrent root");
    let barrier = Arc::new(Barrier::new(4));
    let mut root_futures: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> = Vec::new();
    for _ in 0..4 {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        let path = format!("/v1/prisms/{member_prism}/comments");
        let body = concurrent_root_body.clone();
        let key = concurrent_root_key.clone();
        root_futures.push(Box::pin(async move {
            barrier.wait().await;
            fx_ref
                .call(
                    Method::POST,
                    &path,
                    Some(&fx_ref.tok_owner),
                    Some(body),
                    Some(&key),
                )
                .await
        }));
    }
    let root_results = join_all(root_futures).await;
    let mut concurrent_root_id = None;
    for result in root_results {
        let (status, value) = result?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        let id = state_uuid(&value, "/id")?;
        if let Some(existing) = concurrent_root_id {
            assert_eq!(existing, id);
        } else {
            concurrent_root_id = Some(id);
        }
    }
    let concurrent_root_id = concurrent_root_id.ok_or("missing concurrent root")?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM prism_comments WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(concurrent_root_id)
        .fetch_one(tx.conn())
        .await?;
        let placements: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM prism_comment_placements \
             WHERE tenant_id = $1 AND root_id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(concurrent_root_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!((count, placements), (1, 1), "comment side effect count");
    }

    // Invite review concurrency on the guest root plus a guest reply.
    let invite_prism = fx.create_motion_prism(&scene_multi()).await?;
    let invite_token = fx
        .invite_token(invite_prism, "reaudit-guest@example.test")
        .await?;
    let invite_path = format!("/s/invite/{invite_token}/comments");
    let invite_root_key = format!("guest-root-{}", Uuid::now_v7());
    let invite_root_body = comment_body(&can_anchor(), "Guest root");
    let barrier = Arc::new(Barrier::new(3));
    let mut guest_futures: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> = Vec::new();
    for _ in 0..3 {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        let path = invite_path.clone();
        let body = invite_root_body.clone();
        let key = invite_root_key.clone();
        guest_futures.push(Box::pin(async move {
            barrier.wait().await;
            fx_ref
                .call(Method::POST, &path, None, Some(body), Some(&key))
                .await
        }));
    }
    let guest_results = join_all(guest_futures).await;
    let mut invite_root_id = None;
    for result in guest_results {
        let (status, value) = result?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        let id = state_uuid(&value, "/id")?;
        if let Some(existing) = invite_root_id {
            assert_eq!(existing, id);
        } else {
            invite_root_id = Some(id);
        }
    }
    let invite_root_id = invite_root_id.ok_or("missing invite root")?;
    let invite_reply_key = format!("guest-reply-{}", Uuid::now_v7());
    let invite_reply_body = json!({"body": "Guest reply", "parentId": invite_root_id});
    let (status, invite_reply) = fx
        .call(
            Method::POST,
            &invite_path,
            None,
            Some(invite_reply_body.clone()),
            Some(&invite_reply_key),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{invite_reply}");
    let invite_reply_id = state_uuid(&invite_reply, "/id")?;

    // Proposal creation concurrency and head advance before replay.
    let proposal_prism = fx.create_motion_prism(&scene_multi()).await?;
    let proposal_root = fx
        .add_root(proposal_prism, &can_anchor(), "Keep upright.")
        .await?;
    let proposal_path = format!("/v1/prisms/{proposal_prism}/motion/proposals");
    let proposal_key = format!("proposal-{}", Uuid::now_v7());
    let proposal_body = json!({
        "expectedBaseVersion": 1,
        "threads": [thread_ref(&proposal_root)],
        "instruction": "Keep it upright."
    });
    let captured_before = fx.stub.bodies().len();
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op("reveal", "can", 0.0)],
        vec![(proposal_root.id, "addressed", "Kept upright.")],
    ))?;
    let barrier = Arc::new(Barrier::new(4));
    let mut proposal_futures: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> = Vec::new();
    for _ in 0..4 {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        let path = proposal_path.clone();
        let body = proposal_body.clone();
        let key = proposal_key.clone();
        proposal_futures.push(Box::pin(async move {
            barrier.wait().await;
            fx_ref
                .call(
                    Method::POST,
                    &path,
                    Some(&fx_ref.tok_owner),
                    Some(body),
                    Some(&key),
                )
                .await
        }));
    }
    let proposal_results = join_all(proposal_futures).await;
    let mut proposal_ids = std::collections::BTreeSet::new();
    for result in proposal_results {
        let (status, value) = result?;
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
        proposal_ids.insert(
            value
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        );
    }
    assert_eq!(proposal_ids.len(), 1);
    let proposal_id = Uuid::parse_str(
        proposal_ids
            .iter()
            .next()
            .map(String::as_str)
            .ok_or("missing proposal id")?,
    )?;
    fx.stub.wait_captured(captured_before + 1).await?;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        fx.stub.bodies().len(),
        captured_before + 1,
        "proposal concurrency called the model more than once"
    );
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM prism_motion_proposals WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(proposal_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(count, 1, "proposal side effect count");
    }
    let (status, advanced_proposal) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{proposal_prism}/versions"),
            Some(&fx.tok_owner),
            Some(json!({
                "expectedBaseVersion": 1,
                "bodyContent": scene_multi().to_string()
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{advanced_proposal}");

    // Acceptance concurrency with one key produces one version identity and one accepted head.
    let accept_prism = fx.create_motion_prism(&scene_multi()).await?;
    let accept_root = fx
        .add_root(accept_prism, &can_anchor(), "Keep upright.")
        .await?;
    fx.stub.enqueue(&motion_reply(
        vec![rotation_op("reveal", "can", 0.0)],
        vec![(accept_root.id, "addressed", "Kept upright.")],
    ))?;
    let ready = fx
        .create_ready_proposal(accept_prism, vec![thread_ref(&accept_root)], json!({}))
        .await?;
    let accept_proposal = state_uuid(&ready, "/id")?;
    let accept_digest = state_str(&ready, "/candidateDigest")?.to_owned();
    let accept_path =
        format!("/v1/prisms/{accept_prism}/motion/proposals/{accept_proposal}/accept");
    let accept_key = format!("accept-{}", Uuid::now_v7());
    let accept_body = json!({
        "expectedBaseVersion": 1,
        "candidateDigest": accept_digest,
        "resolveRootIds": [accept_root.id]
    });
    let barrier = Arc::new(Barrier::new(3));
    let mut accept_futures: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> = Vec::new();
    for _ in 0..3 {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        let path = accept_path.clone();
        let body = accept_body.clone();
        let key = accept_key.clone();
        accept_futures.push(Box::pin(async move {
            barrier.wait().await;
            fx_ref
                .call(
                    Method::POST,
                    &path,
                    Some(&fx_ref.tok_owner),
                    Some(body),
                    Some(&key),
                )
                .await
        }));
    }
    let accept_results = join_all(accept_futures).await;
    let mut accept_version_id = None;
    for result in accept_results {
        let (status, value) = result?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        assert_eq!(value.get("version").and_then(Value::as_i64), Some(2));
        let id = state_uuid(&value, "/id")?;
        if let Some(existing) = accept_version_id {
            assert_eq!(existing, id);
        } else {
            accept_version_id = Some(id);
        }
    }
    let accept_version_id = accept_version_id.ok_or("missing accept version")?;
    assert_eq!(fx.versions(accept_prism).await?.len(), 2);

    let state = json!({
        "tenant_a": fx.tenant_a.as_uuid().to_string(),
        "owner": fx.owner.as_uuid().to_string(),
        "tokens": {
            "owner": fx.tok_owner,
            "viewer": fx.tok_viewer,
        },
        "creation": {
            "key": creation_key,
            "body": creation_body,
            "prism_id": creation_prism.to_string(),
        },
        "draft": {
            "key": draft_key,
            "body": draft_body,
            "path": draft_path,
            "chat_id": draft_chat.to_string(),
            "storyboard_id": draft_storyboard.to_string(),
        },
        "member": {
            "prism_id": member_prism.to_string(),
            "root_key": member_root_key,
            "root_body": member_root_body,
            "root_id": member_root.id.to_string(),
            "reply_key": member_reply_key,
            "reply_body": member_reply_body,
            "reply_id": state_uuid(&member_reply, "/id")?.to_string(),
        },
        "invite": {
            "prism_id": invite_prism.to_string(),
            "path": invite_path,
            "root_key": invite_root_key,
            "root_body": invite_root_body,
            "root_id": invite_root_id.to_string(),
            "reply_key": invite_reply_key,
            "reply_body": invite_reply_body,
            "reply_id": invite_reply_id.to_string(),
        },
        "proposal_create": {
            "prism_id": proposal_prism.to_string(),
            "path": proposal_path,
            "key": proposal_key,
            "body": proposal_body,
            "proposal_id": proposal_id.to_string(),
        },
        "proposal_accept": {
            "prism_id": accept_prism.to_string(),
            "path": accept_path,
            "key": accept_key,
            "body": accept_body,
            "version_id": accept_version_id.to_string(),
        },
    });
    let state_path =
        std::env::temp_dir().join(format!("reaudit-replay-state-{}.json", Uuid::now_v7()));
    std::fs::write(&state_path, serde_json::to_vec(&state)?)?;
    let exe = std::env::current_exe()?;
    let output = tokio::process::Command::new(exe)
        .args([NAME, "--nocapture"])
        .env("REAUDIT_REPLAY_CHILD", NAME)
        .env("REAUDIT_REPLAY_STATE", &state_path)
        .env("MOTION_AUTHORING", "off")
        .env("MOTION_REVIEW", "off")
        .env("MOTION_PROPOSALS", "off")
        .env("MOTION_EXPORT", "off")
        .output()
        .await?;
    let _ = std::fs::remove_file(&state_path);
    assert!(
        output.status.success(),
        "replay child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
