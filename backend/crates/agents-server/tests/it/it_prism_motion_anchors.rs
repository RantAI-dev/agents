//! M04: Motion anchor validation against schema-2 groups, selection rules, transitions and the
//! prepared-film cache (every negative has an owner positive control).
use crate::common::*;

use std::error::Error;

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
use tower::ServiceExt;
use uuid::Uuid;

struct Fx {
    app: Router,
    tok_owner: String,
}

fn schema2_scene() -> Value {
    json!({
        "schema": 2, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 180, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [
            {
                "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 120,
                "layers": [
                    {
                        "id": "card", "type": "group", "name": "Card", "z": 1,
                        "inFrame": 0, "outFrameExclusive": 120, "box": [100, 100, 400, 400]
                    },
                    {
                        "id": "child_ok", "type": "shape", "name": "Child ok", "z": 0,
                        "inFrame": 0, "outFrameExclusive": 120, "box": [150, 150, 100, 100],
                        "parent": "card", "shape": "rect", "fill": "#ff8a00"
                    },
                    {
                        "id": "child_hidden", "type": "shape", "name": "Child hidden", "z": 1,
                        "inFrame": 0, "outFrameExclusive": 120, "box": [300, 150, 100, 100],
                        "parent": "card", "shape": "rect", "fill": "#ff8a00",
                        "selectable": false
                    },
                    {
                        "id": "badge", "type": "group", "name": "Badge", "z": 2,
                        "inFrame": 0, "outFrameExclusive": 120, "box": [600, 100, 300, 300],
                        "select": "group"
                    },
                    {
                        "id": "star", "type": "shape", "name": "Star", "z": 0,
                        "inFrame": 0, "outFrameExclusive": 120, "box": [650, 150, 100, 100],
                        "parent": "badge", "shape": "rect", "fill": "#952311"
                    },
                    {
                        "id": "hidden", "type": "shape", "name": "Hidden", "z": 3,
                        "inFrame": 0, "outFrameExclusive": 120, "box": [1400, 400, 100, 100],
                        "shape": "rect", "fill": "#952311", "selectable": false
                    }
                ]
            },
            {
                "id": "outro", "name": "Outro", "startFrame": 120, "durationFrames": 60,
                "transition": {"type": "fade", "durationFrames": 10},
                "layers": [
                    {
                        "id": "end", "type": "shape", "name": "End", "z": 0,
                        "inFrame": 0, "outFrameExclusive": 60, "box": [800, 400, 200, 200],
                        "shape": "ellipse", "fill": "#ff8a00"
                    }
                ]
            }
        ]
    })
}

fn layer_anchor(
    scene_id: &str,
    start: i64,
    end: i64,
    reference: i64,
    layer_id: &str,
    local: [f64; 2],
    stage: [f64; 2],
) -> Value {
    json!({
        "schema": 1, "sceneId": scene_id, "startFrame": start, "endFrameExclusive": end,
        "referenceFrame": reference,
        "sceneOffsetFrames": reference - if scene_id == "reveal" { 0 } else { 120 },
        "fps": 30,
        "target": {"type": "layer", "layerId": layer_id, "local": local, "stage": stage}
    })
}

fn point_anchor(scene_id: &str, start: i64, reference: i64, offset: i64) -> Value {
    json!({
        "schema": 1, "sceneId": scene_id, "startFrame": start, "endFrameExclusive": start + 1,
        "referenceFrame": reference, "sceneOffsetFrames": offset, "fps": 30,
        "target": {"type": "point", "stage": [0.5, 0.5]}
    })
}

fn comment_req(anchor: &Value) -> Value {
    json!({
        "version": 1, "anchorKind": "motion", "anchor": anchor, "body": "anchor probe"
    })
}

impl Fx {
    async fn new() -> Result<Option<Self>, Box<dyn Error>> {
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
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Anchor Tenant')")
            .bind(tenant.as_uuid())
            .bind(format!("anchor-{}", tenant.as_uuid().simple()))
            .execute(migrator.raw_pool())
            .await?;
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Owner')")
            .bind(owner.as_uuid())
            .bind(format!("anchor-{}@motion.local", owner.as_uuid().simple()))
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
        let tok_owner =
            SessionService::issue_bearer_session(&pool, tenant, owner, ClientKind::Mobile, "owner")
                .await?
                .access_token;
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool),
            ..AppState::default()
        });
        Ok(Some(Self { app, tok_owner }))
    }

    async fn call(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
        idem: Option<&str>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.tok_owner))
            .header(header::CONTENT_TYPE, "application/json");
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

    async fn create_motion(&self) -> Result<Uuid, Box<dyn Error>> {
        let (status, value) = self
            .call(
                Method::POST,
                "/v1/prisms",
                Some(json!({
                    "kind": "motion", "title": "Anchor Film", "entryFile": "motion.json",
                    "bodyContent": schema2_scene().to_string(), "files": []
                })),
                Some(&format!("anchor-create-{}", Uuid::now_v7())),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        id(&value)
    }

    async fn post_anchor(
        &self,
        prism_id: Uuid,
        anchor: &Value,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let key = format!("anchor-{}", Uuid::now_v7());
        self.call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/comments"),
            Some(comment_req(anchor)),
            Some(&key),
        )
        .await
    }
}

fn error_code(value: &Value) -> &str {
    value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or("")
}

#[tokio::test]
async fn motion_anchor_targets_resolve_schema2_groups_and_selection() -> Result<(), Box<dyn Error>>
{
    if std::env::var("MOTION_ANCHOR_SCHEMA2_CHILD").is_err() {
        let exe = std::env::current_exe()?;
        let mut command = tokio::process::Command::new(exe);
        command
            .args([
                "motion_anchor_targets_resolve_schema2_groups_and_selection",
                "--nocapture",
            ])
            .env("MOTION_ANCHOR_SCHEMA2_CHILD", "1")
            .env("MOTION_MAX_SCHEMA", "2");
        motion_pilots_on(&mut command);
        let output = command.output().await?;
        assert!(
            output.status.success(),
            "anchor child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_motion().await?;

    // Schema-2 group child resolves and survives the prepared-film cache.
    let child = layer_anchor(
        "reveal",
        10,
        11,
        10,
        "child_ok",
        [0.5, 0.5],
        [200.0 / 1920.0, 200.0 / 1080.0],
    );
    let (status, value) = fx.post_anchor(prism_id, &child).await?;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    let saved: PrismCommentDto = serde_json::from_value(value)?;
    assert_eq!(
        saved.anchor.pointer("/target/layerId"),
        Some(&json!("child_ok"))
    );
    for _ in 0..4 {
        let (status, value) = fx.post_anchor(prism_id, &child).await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
    }

    // Non-selectable layers and default-select groups are rejected; the child control succeeds.
    for (name, layer_id, local, stage) in [
        (
            "non-selectable layer",
            "hidden",
            [0.5, 0.5],
            [1450.0 / 1920.0, 450.0 / 1080.0],
        ),
        (
            "non-selectable group child",
            "child_hidden",
            [0.5, 0.5],
            [350.0 / 1920.0, 200.0 / 1080.0],
        ),
        (
            "group without select group",
            "card",
            [0.5, 0.5],
            [300.0 / 1920.0, 300.0 / 1080.0],
        ),
        (
            "descendant of select group",
            "star",
            [0.5, 0.5],
            [700.0 / 1920.0, 200.0 / 1080.0],
        ),
    ] {
        let anchor = layer_anchor("reveal", 10, 11, 10, layer_id, local, stage);
        let (status, value) = fx.post_anchor(prism_id, &anchor).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {value}");
        assert_eq!(error_code(&value), "invalid_request", "{name}: {value}");
        // Paired positive control.
        let (status, control) = fx.post_anchor(prism_id, &child).await?;
        assert_eq!(status, StatusCode::CREATED, "{name} control: {control}");
    }

    // A group with select:"group" is itself one target.
    let badge = layer_anchor(
        "reveal",
        10,
        11,
        10,
        "badge",
        [0.5, 0.5],
        [750.0 / 1920.0, 250.0 / 1080.0],
    );
    let (status, value) = fx.post_anchor(prism_id, &badge).await?;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    let saved: PrismCommentDto = serde_json::from_value(value)?;
    assert_eq!(
        saved.anchor.pointer("/target/layerId"),
        Some(&json!("badge"))
    );

    // A reference frame inside a transition window rejects layer anchors; frame/point anchors
    // remain available there (paired positive controls).
    let transition_layer = layer_anchor(
        "outro",
        120,
        121,
        120,
        "end",
        [0.5, 0.5],
        [900.0 / 1920.0, 500.0 / 1080.0],
    );
    let (status, value) = fx.post_anchor(prism_id, &transition_layer).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    let (status, point) = fx
        .post_anchor(prism_id, &point_anchor("outro", 120, 120, 0))
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{point}");
    let mut frame = point_anchor("outro", 120, 120, 0);
    if let Some(target) = frame.get_mut("target").and_then(Value::as_object_mut) {
        target.insert("type".to_owned(), json!("frame"));
        target.remove("stage");
    }
    let (status, value) = fx.post_anchor(prism_id, &frame).await?;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    // Outside the transition window the same layer target succeeds.
    let outside = layer_anchor(
        "outro",
        130,
        131,
        130,
        "end",
        [0.5, 0.5],
        [900.0 / 1920.0, 500.0 / 1080.0],
    );
    let (status, value) = fx.post_anchor(prism_id, &outside).await?;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    Ok(())
}
