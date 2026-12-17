//! Motion review comments: anchors, revisions, placements, idempotency, invite scope and tenancy.
use crate::common::*;

use std::error::Error;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::routes_prisms_billing::dto::{
    PrismCommentDto, PrismCommentPlacementDto, PrismCommentsResponse,
};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::sync::Barrier;
use tokio::task::JoinSet;
use tower::ServiceExt;
use uuid::Uuid;

struct Fx {
    migrator: DbPool,
    app: Router,
    tenant_a: TenantId,
    owner: UserId,
    owner_email: String,
    viewer: UserId,
    tok_owner: String,
    tok_viewer: String,
    tok_outsider: String,
}

fn scene_v1() -> Value {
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
                        "id": "dot", "type": "shape", "name": "Dot", "z": 0,
                        "inFrame": 30, "outFrameExclusive": 60, "box": [100, 100, 120, 120],
                        "shape": "ellipse", "fill": "#ff8a00"
                    }
                ]
            },
            {
                "id": "second", "name": "Second", "startFrame": 90, "durationFrames": 90,
                "layers": [
                    {
                        "id": "second", "type": "shape", "name": "Second", "z": 0,
                        "inFrame": 0, "outFrameExclusive": 90, "box": [900, 500, 120, 120],
                        "shape": "ellipse", "fill": "#ff8a00"
                    }
                ]
            }
        ]
    })
}

fn scene_v2() -> Value {
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 150, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [
            {
                "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 60,
                "layers": [
                    {
                        "id": "headline", "type": "text", "name": "Headline", "z": 1,
                        "inFrame": 0, "outFrameExclusive": 60, "box": [120, 320, 1040, 240],
                        "text": "Bright by nature.",
                        "style": {"font": "brand-sans", "size": 108, "weight": 800, "fill": "#952311"}
                    },
                    {
                        "id": "can", "type": "shape", "name": "Can", "z": 2,
                        "inFrame": 0, "outFrameExclusive": 60, "box": [1300, 200, 400, 600],
                        "shape": "rect", "fill": "#ff8a00"
                    }
                ]
            },
            {
                "id": "second", "name": "Second", "startFrame": 60, "durationFrames": 90,
                "layers": [
                    {
                        "id": "second", "type": "shape", "name": "Second", "z": 0,
                        "inFrame": 0, "outFrameExclusive": 90, "box": [900, 500, 120, 120],
                        "shape": "ellipse", "fill": "#ff8a00"
                    }
                ]
            }
        ]
    })
}

fn can_stage() -> [f64; 2] {
    [1500.0 / 1920.0, 500.0 / 1080.0]
}

fn base_anchor() -> Value {
    let [sx, sy] = can_stage();
    json!({
        "schema": 1,
        "sceneId": "reveal",
        "startFrame": 72,
        "endFrameExclusive": 73,
        "referenceFrame": 72,
        "sceneOffsetFrames": 72,
        "fps": 30,
        "target": {
            "type": "layer",
            "layerId": "can",
            "local": [0.5, 0.5],
            "stage": [sx, sy]
        }
    })
}

fn comment_body(anchor: &Value, body: &str, version: Option<i32>) -> Value {
    let mut value = json!({
        "anchorKind": "motion",
        "anchor": anchor,
        "body": body,
    });
    if let Some(version) = version
        && let Some(map) = value.as_object_mut()
    {
        map.insert("version".to_owned(), json!(version));
    }
    value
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
        let tenant_a = TenantId::new();
        let tenant_b = TenantId::new();
        let owner = UserId::new();
        let viewer = UserId::new();
        let outsider = UserId::new();
        let owner_email = format!("owner-{}@motion-comments.local", owner.as_uuid().simple());
        let viewer_email = format!("viewer-{}@motion-comments.local", viewer.as_uuid().simple());
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'A'), ($3, $4, 'B')")
            .bind(tenant_a.as_uuid())
            .bind(format!("motion-a-{}", tenant_a.as_uuid().simple()))
            .bind(tenant_b.as_uuid())
            .bind(format!("motion-b-{}", tenant_b.as_uuid().simple()))
            .execute(migrator.raw_pool())
            .await?;
        sqlx::query(
            "INSERT INTO users (id, email, display_name) \
             VALUES ($1, $2, 'Owner A'), ($3, $4, 'Viewer A'), ($5, $6, 'Outsider B')",
        )
        .bind(owner.as_uuid())
        .bind(&owner_email)
        .bind(viewer.as_uuid())
        .bind(&viewer_email)
        .bind(outsider.as_uuid())
        .bind(format!(
            "outsider-{}@motion-comments.local",
            outsider.as_uuid().simple()
        ))
        .execute(migrator.raw_pool())
        .await?;
        for (tenant, user, role, name, perms) in [
            (tenant_a, owner, "admin", "Admin", "ARRAY['*']"),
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
        let tok_owner = SessionService::issue_bearer_session(
            &pool,
            tenant_a,
            owner,
            ClientKind::Mobile,
            "owner",
        )
        .await?
        .access_token;
        let tok_viewer = SessionService::issue_bearer_session(
            &pool,
            tenant_a,
            viewer,
            ClientKind::Mobile,
            "viewer",
        )
        .await?
        .access_token;
        let tok_outsider = SessionService::issue_bearer_session(
            &pool,
            tenant_b,
            outsider,
            ClientKind::Mobile,
            "outsider",
        )
        .await?
        .access_token;
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool),
            ..AppState::default()
        });
        Ok(Some(Self {
            migrator,
            app,
            tenant_a,
            owner,
            owner_email,
            viewer,
            tok_owner,
            tok_viewer,
            tok_outsider,
        }))
    }

    async fn call(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
        idem: Option<&str>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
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
            serde_json::from_slice(&bytes).map_err(|err| {
                std::io::Error::other(format!(
                    "status {status} body {:?} error {err}",
                    String::from_utf8_lossy(&bytes)
                ))
            })?
        };
        Ok((status, value))
    }

    async fn create_motion_prism(&self, scene: &Value) -> Result<Uuid, Box<dyn Error>> {
        let (status, value) = self
            .call(
                Method::POST,
                "/v1/prisms",
                Some(&self.tok_owner),
                Some(json!({
                    "kind": "motion",
                    "title": "Motion Review",
                    "entryFile": "motion.json",
                    "bodyContent": scene.to_string(),
                    "files": [],
                })),
                Some(&format!("review-create-{}", Uuid::now_v7())),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        id(&value)
    }

    async fn add_version(&self, prism_id: Uuid, scene: &Value) -> Result<(), Box<dyn Error>> {
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/versions"),
                Some(&self.tok_owner),
                Some(json!({
                    "expectedBaseVersion": 1,
                    "bodyContent": scene.to_string()
                })),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(())
    }

    async fn create_root(
        &self,
        prism_id: Uuid,
        anchor: &Value,
        body: &str,
        key: Option<&str>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/comments"),
            Some(&self.tok_owner),
            Some(comment_body(anchor, body, Some(1))),
            key,
        )
        .await
    }

    async fn create_motion_root_on(
        &self,
        prism_id: Uuid,
        anchor: &Value,
        body: &str,
        version: i32,
    ) -> Result<PrismCommentDto, Box<dyn Error>> {
        let key = format!("root-{}", Uuid::now_v7());
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/comments"),
                Some(&self.tok_owner),
                Some(comment_body(anchor, body, Some(version))),
                Some(&key),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        Ok(serde_json::from_value(value)?)
    }

    async fn create_motion_root(
        &self,
        prism_id: Uuid,
        anchor: &Value,
        body: &str,
    ) -> Result<PrismCommentDto, Box<dyn Error>> {
        self.create_motion_root_on(prism_id, anchor, body, 1).await
    }

    async fn list_comments(
        &self,
        prism_id: Uuid,
        token: &str,
        query: &str,
    ) -> Result<PrismCommentsResponse, Box<dyn Error>> {
        let path = if query.is_empty() {
            format!("/v1/prisms/{prism_id}/comments")
        } else {
            format!("/v1/prisms/{prism_id}/comments?{query}")
        };
        let (status, value) = self
            .call(Method::GET, &path, Some(token), None, None)
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(serde_json::from_value(value)?)
    }

    async fn invite(
        &self,
        prism_id: Uuid,
        email: &str,
        version: Option<i32>,
    ) -> Result<String, Box<dyn Error>> {
        let mut body = json!({
            "principalKind": "user",
            "email": email,
            "accessLevel": "view",
        });
        if let Some(version) = version
            && let Some(map) = body.as_object_mut()
        {
            map.insert("version".to_owned(), json!(version));
        }
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/grants"),
                Some(&self.tok_owner),
                Some(body),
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

    async fn grant_view(&self, prism_id: Uuid) -> Result<(), Box<dyn Error>> {
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/grants"),
                Some(&self.tok_owner),
                Some(json!({
                    "principalKind": "user",
                    "principalId": self.viewer.as_uuid(),
                    "accessLevel": "view"
                })),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(())
    }
}

fn error_code(value: &Value) -> &str {
    value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or("")
}

async fn assert_validation_matrix(fx: &Fx, prism_id: Uuid) -> Result<(), Box<dyn Error>> {
    let base = base_anchor();
    let valid_point = json!({
        "schema": 1, "sceneId": "reveal", "startFrame": 72, "endFrameExclusive": 73,
        "referenceFrame": 72, "sceneOffsetFrames": 72, "fps": 30,
        "target": {"type": "point", "stage": [0.25, 0.4]}
    });
    let valid_frame = json!({
        "schema": 1, "sceneId": "reveal", "startFrame": 72, "endFrameExclusive": 73,
        "referenceFrame": 72, "sceneOffsetFrames": 72, "fps": 30,
        "target": {"type": "frame"}
    });
    let mut invalid_cases: Vec<(&str, Value, StatusCode)> = Vec::new();

    let missing_version = comment_body(&base, "missing version", None);
    invalid_cases.push(("missing version", missing_version, StatusCode::BAD_REQUEST));
    let unknown_version = comment_body(&base, "unknown version", Some(99));
    invalid_cases.push(("unknown version", unknown_version, StatusCode::NOT_FOUND));

    let mut schema_two = base.clone();
    if let Some(map) = schema_two.as_object_mut() {
        map.insert("schema".to_owned(), json!(2));
    }
    invalid_cases.push((
        "schema",
        comment_body(&schema_two, "schema", Some(1)),
        StatusCode::BAD_REQUEST,
    ));

    for (name, patch) in [
        ("negative start", json!({"startFrame": -1})),
        ("end past film", json!({"endFrameExclusive": 181})),
        ("reference before start", json!({"referenceFrame": 71})),
        (
            "reference at end",
            json!({"referenceFrame": 73, "endFrameExclusive": 73}),
        ),
        (
            "cross shot",
            json!({"startFrame": 80, "endFrameExclusive": 100, "referenceFrame": 85}),
        ),
        (
            "reference in another shot",
            json!({"startFrame": 88, "referenceFrame": 95, "endFrameExclusive": 100}),
        ),
        ("scene id", json!({"sceneId": "second"})),
        ("scene offset", json!({"sceneOffsetFrames": 71})),
        ("fps", json!({"fps": 60})),
    ] {
        let mut value = base.clone();
        if let Some(map) = value.as_object_mut()
            && let Some(object) = patch.as_object()
        {
            for (key, field) in object {
                map.insert(key.clone(), field.clone());
            }
        }
        invalid_cases.push((
            name,
            comment_body(&value, name, Some(1)),
            StatusCode::BAD_REQUEST,
        ));
    }

    let mut target_patches: Vec<(&str, Value)> = vec![
        ("ghost layer", json!({"layerId": "ghost"})),
        ("layer in other shot", json!({"layerId": "second"})),
        ("layer missing local", json!({"local": null})),
        ("layer missing stage", json!({"stage": null})),
        ("local out of range", json!({"local": [1.1, 0.5]})),
        ("local negative", json!({"local": [-0.1, 0.5]})),
        ("stage out of range", json!({"stage": [0.5, 1.2]})),
        ("stage wrong length", json!({"stage": [0.5]})),
        (
            "unknown target type",
            json!({"type": "selector", "stage": [0.2, 0.3]}),
        ),
        (
            "point with layer",
            json!({"type": "point", "layerId": "can", "stage": [0.2, 0.3]}),
        ),
        (
            "point with local",
            json!({"type": "point", "local": [0.5, 0.5], "stage": [0.2, 0.3]}),
        ),
        (
            "point missing stage",
            json!({"type": "point", "stage": null}),
        ),
        (
            "frame with stage",
            json!({"type": "frame", "stage": [0.2, 0.3]}),
        ),
        (
            "frame with layer",
            json!({"type": "frame", "layerId": "can"}),
        ),
        (
            "frame with local",
            json!({"type": "frame", "local": [0.5, 0.5]}),
        ),
        (
            "unknown target property",
            json!({"url": "https://example.test/a.png"}),
        ),
    ];
    for (name, patch) in target_patches.drain(..) {
        let mut value = base.clone();
        if let Some(map) = value.as_object_mut()
            && let Some(target) = map.get_mut("target").and_then(Value::as_object_mut)
            && let Some(object) = patch.as_object()
        {
            for (key, field) in object {
                target.insert(key.clone(), field.clone());
            }
        }
        invalid_cases.push((
            name,
            comment_body(&value, name, Some(1)),
            StatusCode::BAD_REQUEST,
        ));
    }

    let mut hidden = base.clone();
    if let Some(target) = hidden.get_mut("target").and_then(Value::as_object_mut) {
        target.insert("layerId".to_owned(), json!("dot"));
        target.insert("stage".to_owned(), json!([160.0 / 1920.0, 160.0 / 1080.0]));
    }
    invalid_cases.push((
        "hidden layer",
        comment_body(&hidden, "hidden layer", Some(1)),
        StatusCode::BAD_REQUEST,
    ));

    let mut far_stage = base.clone();
    if let Some(target) = far_stage.get_mut("target").and_then(Value::as_object_mut) {
        let [sx, sy] = can_stage();
        target.insert("stage".to_owned(), json!([sx + 3.0 / 1920.0, sy]));
    }
    invalid_cases.push((
        "stage beyond 2px",
        comment_body(&far_stage, "stage beyond 2px", Some(1)),
        StatusCode::BAD_REQUEST,
    ));

    for (name, extra) in [
        ("top selector", json!({"selector": "#can"})),
        ("top url", json!({"url": "https://example.test/x"})),
        ("top html", json!({"html": "<b>x</b>"})),
        ("top identity", json!({"authorUserId": Uuid::now_v7()})),
        ("target selector", json!({"target": {"selector": "#can"}})),
    ] {
        let mut value = base.clone();
        if name.starts_with("target")
            && let Some(target) = value.get_mut("target").and_then(Value::as_object_mut)
            && let Some(inner) = extra.get("target").and_then(Value::as_object)
        {
            for (key, field) in inner {
                target.insert(key.clone(), field.clone());
            }
        } else if let Some(map) = value.as_object_mut()
            && let Some(object) = extra.as_object()
        {
            for (key, field) in object {
                map.insert(key.clone(), field.clone());
            }
        }
        invalid_cases.push((
            name,
            comment_body(&value, name, Some(1)),
            StatusCode::BAD_REQUEST,
        ));
    }

    for (index, (name, body, expected)) in invalid_cases.into_iter().enumerate() {
        let control = fx
            .create_root(
                prism_id,
                &base,
                &format!("valid control {index}"),
                Some(&format!("control-{index}-{}", Uuid::now_v7())),
            )
            .await?;
        assert_eq!(
            control.0,
            StatusCode::CREATED,
            "control {index} {name}: {}",
            control.1
        );
        let key = format!("bad-{index}-{}", Uuid::now_v7());
        let (status, value) = fx
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/comments"),
                Some(&fx.tok_owner),
                Some(body),
                Some(&key),
            )
            .await?;
        assert_eq!(status, expected, "{name}: {value}");
        if expected == StatusCode::BAD_REQUEST {
            assert_eq!(error_code(&value), "invalid_request", "{name}: {value}");
        }
    }

    // Valid edge cases: default reference, end on a cut, last frame, point, frame, 1px tolerance.
    let mut default_ref = base.clone();
    default_ref
        .as_object_mut()
        .ok_or("anchor object")?
        .remove("referenceFrame");
    let control = fx
        .create_motion_root(prism_id, &default_ref, "default reference")
        .await?;
    assert_eq!(
        control.anchor.get("referenceFrame").and_then(Value::as_i64),
        Some(72)
    );
    let cut_end = json!({
        "schema": 1, "sceneId": "reveal", "startFrame": 80, "endFrameExclusive": 90,
        "referenceFrame": 89, "sceneOffsetFrames": 89, "fps": 30,
        "target": {"type": "frame"}
    });
    fx.create_motion_root(prism_id, &cut_end, "end on cut")
        .await?;
    let last_frame = json!({
        "schema": 1, "sceneId": "second", "startFrame": 179, "endFrameExclusive": 180,
        "referenceFrame": 179, "sceneOffsetFrames": 89, "fps": 30,
        "target": {"type": "layer", "layerId": "second", "local": [0.5, 0.5],
                   "stage": [960.0 / 1920.0, 560.0 / 1080.0]}
    });
    fx.create_motion_root(prism_id, &last_frame, "last frame")
        .await?;
    fx.create_motion_root(prism_id, &valid_point, "point anchor")
        .await?;
    fx.create_motion_root(prism_id, &valid_frame, "frame anchor")
        .await?;
    let dot = json!({
        "schema": 1, "sceneId": "reveal", "startFrame": 45, "endFrameExclusive": 46,
        "referenceFrame": 45, "sceneOffsetFrames": 45, "fps": 30,
        "target": {"type": "layer", "layerId": "dot", "local": [0.5, 0.5],
                   "stage": [160.0 / 1920.0, 160.0 / 1080.0]}
    });
    fx.create_motion_root(prism_id, &dot, "visible dot").await?;
    let mut near_stage = base.clone();
    if let Some(target) = near_stage.get_mut("target").and_then(Value::as_object_mut) {
        let [sx, sy] = can_stage();
        target.insert("stage".to_owned(), json!([sx + 1.0 / 1920.0, sy]));
    }
    fx.create_motion_root(prism_id, &near_stage, "within 2px")
        .await?;

    // Body length 1-4000 characters using the server's character count.
    let long_ok = "é".repeat(4000);
    let control = fx
        .create_root(
            prism_id,
            &base,
            &long_ok,
            Some(&format!("long-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(control.0, StatusCode::CREATED, "{}", control.1);
    for (name, body) in [
        ("empty body", "   ".to_owned()),
        ("too long", "é".repeat(4001)),
    ] {
        let ctrl = fx
            .create_root(
                prism_id,
                &base,
                "body control",
                Some(&format!("bctrl-{}", Uuid::now_v7())),
            )
            .await?;
        assert_eq!(ctrl.0, StatusCode::CREATED, "{name}: {}", ctrl.1);
        let (status, value) = fx
            .create_root(
                prism_id,
                &base,
                &body,
                Some(&format!("badbody-{}", Uuid::now_v7())),
            )
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {value}");
        assert_eq!(error_code(&value), "invalid_request", "{name}: {value}");
    }
    Ok(())
}

#[tokio::test]
async fn motion_anchor_validation_has_a_positive_control_for_every_negative_case()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_motion_prism(&scene_v1()).await?;
    assert_validation_matrix(&fx, prism_id).await?;

    // The general comment form is refused on a Motion Prism (chosen remediation contract).
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/comments"),
            Some(&fx.tok_owner),
            Some(json!({"body": "general note", "version": 1})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "invalid_request");
    let _ = (id, StatusCode::OK);

    // Motion anchors require a Motion Prism; HTML keeps its own comments.
    let html = "<h1>Not a film</h1>";
    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            Some(&fx.tok_owner),
            Some(json!({
                "kind": "html", "title": "HTML", "entryFile": "index.html",
                "bodyContent": html, "files": []
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let html_id = id(&value)?;
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{html_id}/comments"),
            Some(&fx.tok_owner),
            Some(comment_body(&base_anchor(), "motion on html", Some(1))),
            Some(&format!("html-motion-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{html_id}/comments"),
            Some(&fx.tok_owner),
            Some(json!({"body": "html control", "version": 1})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    Ok(())
}

#[tokio::test]
async fn motion_revisions_idempotency_and_concurrent_replies() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_motion_prism(&scene_v1()).await?;
    let anchor = base_anchor();

    // Missing key on a motion root is refused; the keyed control succeeds.
    let (status, value) = fx.create_root(prism_id, &anchor, "no key", None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "idempotency_key_required", "{value}");
    let root_key = format!("root-{}", Uuid::now_v7());
    let root_body = "root note";
    let (status, first_value) = fx
        .create_root(prism_id, &anchor, root_body, Some(&root_key))
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{first_value}");
    let root: PrismCommentDto = serde_json::from_value(first_value.clone())?;
    assert_eq!(root.revision, 1);
    assert_eq!(root.anchor_kind, "motion");
    assert_eq!(root.placements.len(), 1);
    let first_placement = root
        .placements
        .first()
        .ok_or("missing original placement")?;
    assert_eq!(first_placement.version, 1);
    assert_eq!(first_placement.mapping_state, "exact");
    assert_eq!(first_placement.placement_revision, 1);
    assert_eq!(first_placement.anchor, root.anchor);

    // Same key + same payload replays the stored response.
    let (status, replay) = fx
        .create_root(prism_id, &anchor, root_body, Some(&root_key))
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{replay}");
    assert_eq!(id(&replay)?, root.id);
    assert_eq!(
        fx.list_comments(prism_id, &fx.tok_owner, "")
            .await?
            .data
            .len(),
        1
    );

    // Same key + different payload conflicts; a fresh key succeeds.
    let (status, conflict) = fx
        .create_root(prism_id, &anchor, "different payload", Some(&root_key))
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(error_code(&conflict), "idempotency_conflict", "{conflict}");
    let (status, fresh) = fx
        .create_root(
            prism_id,
            &anchor,
            "different payload",
            Some(&format!("fresh-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{fresh}");

    // Replies: missing key refused, inherited version/anchor, no overrides, no nesting.
    let reply_path = format!("/v1/prisms/{prism_id}/comments");
    let reply_payload = |body: &str| {
        json!({
            "body": body,
            "parentId": root.id,
            "version": 1,
            "anchorKind": "motion",
            "anchor": root.anchor,
        })
    };
    let (status, value) = fx
        .call(
            Method::POST,
            &reply_path,
            Some(&fx.tok_owner),
            Some(reply_payload("reply no key")),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "idempotency_key_required", "{value}");
    let reply_key = format!("reply-{}", Uuid::now_v7());
    let (status, value) = fx
        .call(
            Method::POST,
            &reply_path,
            Some(&fx.tok_owner),
            Some(reply_payload("first reply")),
            Some(&reply_key),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    let reply: PrismCommentDto = serde_json::from_value(value)?;
    assert_eq!(reply.parent_id, Some(root.id));
    assert_eq!(reply.version, root.version);
    assert_eq!(reply.anchor_kind, root.anchor_kind);
    assert_eq!(reply.anchor, root.anchor);
    assert_eq!(reply.revision, 2);
    assert_eq!(
        fx.call(
            Method::POST,
            &reply_path,
            Some(&fx.tok_owner),
            Some(reply_payload("first reply")),
            Some(&reply_key),
        )
        .await?
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        fx.list_comments(prism_id, &fx.tok_owner, "")
            .await?
            .data
            .iter()
            .find(|c| c.id == root.id)
            .map(|c| c.revision),
        Some(2)
    );
    let (status, conflict) = fx
        .call(
            Method::POST,
            &reply_path,
            Some(&fx.tok_owner),
            Some(reply_payload("changed reply")),
            Some(&reply_key),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(error_code(&conflict), "idempotency_conflict", "{conflict}");

    for (name, patch) in [
        ("version override", json!({"version": 2})),
        ("anchor kind override", json!({"anchorKind": "general"})),
        ("anchor override", json!({"anchor": {"schema": 1}})),
        ("nested reply", json!({"parentId": reply.id})),
    ] {
        let mut body = reply_payload("override");
        if let Some(map) = body.as_object_mut()
            && let Some(fields) = patch.as_object()
        {
            for (key, value) in fields {
                map.insert(key.clone(), value.clone());
            }
        }
        let control = fx
            .call(
                Method::POST,
                &reply_path,
                Some(&fx.tok_owner),
                Some(reply_payload(&format!("control {name}"))),
                Some(&format!("rctrl-{}", Uuid::now_v7())),
            )
            .await?;
        assert_eq!(control.0, StatusCode::CREATED, "{name}: {}", control.1);
        let (status, value) = fx
            .call(
                Method::POST,
                &reply_path,
                Some(&fx.tok_owner),
                Some(body),
                Some(&format!("badreply-{}", Uuid::now_v7())),
            )
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {value}");
    }

    // Thread revision bumps on text edit, resolve, reopen and reply deletion.
    let before = fx
        .list_comments(prism_id, &fx.tok_owner, "")
        .await?
        .data
        .into_iter()
        .find(|c| c.id == root.id)
        .ok_or("root missing")?
        .revision;
    let (status, edited) = fx
        .call(
            Method::PATCH,
            &format!("/v1/prisms/{prism_id}/comments/{}", reply.id),
            Some(&fx.tok_owner),
            Some(json!({"body": "edited reply"})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{edited}");
    let edited: PrismCommentDto = serde_json::from_value(edited)?;
    assert_eq!(edited.revision, before + 1);
    let (status, resolved) = fx
        .call(
            Method::PATCH,
            &format!("/v1/prisms/{prism_id}/comments/{}", root.id),
            Some(&fx.tok_owner),
            Some(json!({"status": "resolved", "resolvedInVersion": 1})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    let resolved: PrismCommentDto = serde_json::from_value(resolved)?;
    assert_eq!(resolved.revision, before + 2);
    let (status, reopened) = fx
        .call(
            Method::PATCH,
            &format!("/v1/prisms/{prism_id}/comments/{}", root.id),
            Some(&fx.tok_owner),
            Some(json!({"status": "open"})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    let reopened: PrismCommentDto = serde_json::from_value(reopened)?;
    assert_eq!(reopened.status, "open");
    assert_eq!(reopened.revision, before + 3);
    let (status, _) = fx
        .call(
            Method::DELETE,
            &format!("/v1/prisms/{prism_id}/comments/{}", reply.id),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Ten concurrent replies: exact +10 revision and no lost reply.
    let state = fx.list_comments(prism_id, &fx.tok_owner, "").await?;
    let root_before = state
        .data
        .iter()
        .find(|c| c.id == root.id)
        .ok_or("root missing")?
        .revision;
    let replies_before = state
        .data
        .iter()
        .filter(|c| c.parent_id == Some(root.id))
        .count();
    let barrier = std::sync::Arc::new(Barrier::new(10));
    let mut tasks = JoinSet::new();
    for index in 0..10 {
        let app = fx.app.clone();
        let token = fx.tok_owner.clone();
        let barrier = barrier.clone();
        let body = json!({
            "body": format!("concurrent {index}"),
            "parentId": root.id,
            "version": 1,
            "anchorKind": "motion",
            "anchor": root.anchor,
        });
        tasks.spawn(async move {
            barrier.wait().await;
            let outcome: Result<(StatusCode, Value), Box<dyn Error + Send + Sync>> = async {
                let request = Request::builder()
                    .method(Method::POST)
                    .uri(format!("/v1/prisms/{prism_id}/comments"))
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(
                        "Idempotency-Key",
                        format!("concat-{index}-{}", Uuid::now_v7()),
                    )
                    .body(Body::from(body.to_string()))?;
                let response = app.oneshot(request).await?;
                let status = response.status();
                let bytes = response.into_body().collect().await?.to_bytes();
                let value: Value = serde_json::from_slice(&bytes)?;
                Ok((status, value))
            }
            .await;
            outcome.map_err(|err| err.to_string())
        });
    }
    let mut completed = 0;
    while let Some(result) = tasks.join_next().await {
        let joined = result.map_err(|err| -> Box<dyn Error> {
            Box::new(std::io::Error::other(err.to_string()))
        })?;
        let (status, value) =
            joined.map_err(|err| -> Box<dyn Error> { Box::new(std::io::Error::other(err)) })?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        completed += 1;
    }
    assert_eq!(completed, 10);
    let after = fx.list_comments(prism_id, &fx.tok_owner, "").await?;
    let root_after = after
        .data
        .iter()
        .find(|c| c.id == root.id)
        .ok_or("root missing")?;
    assert_eq!(root_after.revision, root_before + 10);
    let replies_after = after
        .data
        .iter()
        .filter(|c| c.parent_id == Some(root.id))
        .count();
    assert_eq!(replies_after, replies_before + 10);
    for index in 0..10 {
        let expected = format!("concurrent {index}");
        assert!(
            after.data.iter().any(|c| c.body == expected),
            "lost concurrent reply {index}"
        );
    }

    // Root paging keeps every reply on its root page and returns an opaque cursor.
    fx.create_motion_root(prism_id, &anchor, "second root")
        .await?;
    let page = fx.list_comments(prism_id, &fx.tok_owner, "limit=1").await?;
    assert!(page.data.len() > 1, "root page must include replies");
    assert!(page.next_cursor.is_some());
    assert!(
        page.data
            .iter()
            .all(|comment| comment.id == root.id || comment.parent_id == Some(root.id))
    );
    let next = page.next_cursor.ok_or("missing next cursor")?;
    let page_two = fx
        .list_comments(prism_id, &fx.tok_owner, &format!("limit=1&cursor={next}"))
        .await?;
    assert_eq!(page_two.data.len(), 1);
    let next_two = page_two.next_cursor.ok_or("missing second next cursor")?;
    let page_three = fx
        .list_comments(
            prism_id,
            &fx.tok_owner,
            &format!("limit=1&cursor={next_two}"),
        )
        .await?;
    assert_eq!(page_three.data.len(), 1);
    assert!(page_three.next_cursor.is_none());
    Ok(())
}

fn schema2_scene() -> Value {
    let mut scene = scene_v1();
    if let Some(map) = scene.as_object_mut() {
        map.insert("schema".to_owned(), json!(2));
    }
    scene
}

/// The comment route validates a stored scene under `MOTION_MAX_SCHEMA`; re-exec this test
/// binary with the setting so a schema-2 version stored while writes are enabled is accepted.
#[tokio::test]
async fn motion_schema2_scene_anchor_validation() -> Result<(), Box<dyn Error>> {
    if std::env::var("MOTION_SCHEMA2_CHILD").is_err() {
        let exe = std::env::current_exe()?;
        let mut command = tokio::process::Command::new(exe);
        command
            .args(["motion_schema2_scene_anchor_child", "--nocapture"])
            .env("MOTION_SCHEMA2_CHILD", "1")
            .env("MOTION_MAX_SCHEMA", "2");
        motion_pilots_on(&mut command);
        let output = command.output().await?;
        assert!(
            output.status.success(),
            "schema-2 anchor child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }
    run_schema2_anchor_case().await
}

#[tokio::test]
async fn motion_schema2_scene_anchor_child() -> Result<(), Box<dyn Error>> {
    if std::env::var("MOTION_SCHEMA2_CHILD").is_err() {
        return Ok(());
    }
    run_schema2_anchor_case().await
}

async fn run_schema2_anchor_case() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_motion_prism(&scene_v1()).await?;
    // Schema-2 writes are gated by MOTION_MAX_SCHEMA, so seed the stored version body directly
    // and prove the comment route reads it with the same schema ceiling.
    let mut tx = fx
        .migrator
        .begin_tenant(fx.tenant_a, Some(fx.owner))
        .await?;
    let updated = sqlx::query(
        "UPDATE prism_versions SET body_content = $1 \
         WHERE tenant_id = $2 AND prism_id = $3 AND version = 1",
    )
    .bind(schema2_scene().to_string())
    .bind(fx.tenant_a.as_uuid())
    .bind(prism_id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(updated.rows_affected(), 1);

    let anchor = base_anchor();
    let root = fx
        .create_motion_root(prism_id, &anchor, "schema 2 positive")
        .await?;
    assert_eq!(root.anchor.get("schema").and_then(Value::as_i64), Some(1));
    let stage = root
        .anchor
        .pointer("/target/stage")
        .and_then(Value::as_array)
        .ok_or("missing stage")?;
    let [sx, sy] = can_stage();
    assert_eq!(stage.len(), 2);
    let x = stage.first().and_then(Value::as_f64).ok_or("stage x")?;
    let y = stage.get(1).and_then(Value::as_f64).ok_or("stage y")?;
    assert!((x - sx).abs() < 1e-9 && (y - sy).abs() < 1e-9);

    let mut far = anchor.clone();
    if let Some(target) = far.get_mut("target").and_then(Value::as_object_mut) {
        target.insert("stage".to_owned(), json!([sx + 3.0 / 1920.0, sy]));
    }
    let (status, value) = fx
        .create_root(
            prism_id,
            &far,
            "schema 2 beyond 2px",
            Some(&format!("s2-far-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");

    let mut wrong_schema = anchor.clone();
    if let Some(map) = wrong_schema.as_object_mut() {
        map.insert("schema".to_owned(), json!(2));
    }
    let (status, value) = fx
        .create_root(
            prism_id,
            &wrong_schema,
            "anchor schema is not the scene schema",
            Some(&format!("s2-schema-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    Ok(())
}

#[tokio::test]
async fn motion_placements_tenancy_and_invite_scope() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_motion_prism(&scene_v1()).await?;
    fx.add_version(prism_id, &scene_v2()).await?;
    fx.grant_view(prism_id).await?;
    let anchor = base_anchor();
    let root = fx.create_motion_root(prism_id, &anchor, "v1 root").await?;

    // Placement validation: stale revision 409 and original version invariant.
    let [sx, sy] = can_stage();
    let v2_anchor = json!({
        "schema": 1, "sceneId": "reveal", "startFrame": 30, "endFrameExclusive": 31,
        "referenceFrame": 30, "sceneOffsetFrames": 30, "fps": 30,
        "target": {"type": "layer", "layerId": "can", "local": [0.5, 0.5],
                   "stage": [sx, sy]}
    });
    let placement_path = format!("/v1/prisms/{prism_id}/comments/{}/placements/2", root.id);
    let (status, value) = fx
        .call(
            Method::PUT,
            &placement_path,
            Some(&fx.tok_viewer),
            Some(json!({"anchor": v2_anchor, "expectedPlacementRevision": 0})),
            Some(&format!("viewer-repin-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(error_code(&value), "permission_denied", "{value}");
    let (status, placed_value) = fx
        .call(
            Method::PUT,
            &placement_path,
            Some(&fx.tok_owner),
            Some(json!({"anchor": v2_anchor, "expectedPlacementRevision": 0})),
            Some(&format!("repin-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{placed_value}");
    let placed: PrismCommentPlacementDto = serde_json::from_value(placed_value)?;
    assert_eq!(placed.mapping_state, "manually_pinned");
    assert_eq!(placed.placement_revision, 1);
    let (status, stale) = fx
        .call(
            Method::PUT,
            &placement_path,
            Some(&fx.tok_owner),
            Some(json!({"anchor": v2_anchor, "expectedPlacementRevision": 0})),
            Some(&format!("stale-repin-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    let (status, repinned_value) = fx
        .call(
            Method::PUT,
            &placement_path,
            Some(&fx.tok_owner),
            Some(json!({"anchor": v2_anchor, "expectedPlacementRevision": 1})),
            Some(&format!("repin-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{repinned_value}");
    let repinned: PrismCommentPlacementDto = serde_json::from_value(repinned_value)?;
    assert_eq!(repinned.placement_revision, 2);

    let original_path = format!("/v1/prisms/{prism_id}/comments/{}/placements/1", root.id);
    let changed_anchor = json!({
        "schema": 1, "sceneId": "reveal", "startFrame": 72, "endFrameExclusive": 73,
        "referenceFrame": 72, "sceneOffsetFrames": 72, "fps": 30,
        "target": {"type": "point", "stage": [0.25, 0.4]}
    });
    let (status, value) = fx
        .call(
            Method::PUT,
            &original_path,
            Some(&fx.tok_owner),
            Some(json!({"anchor": changed_anchor, "expectedPlacementRevision": 1})),
            Some(&format!("original-repin-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    let (status, original_value) = fx
        .call(
            Method::PUT,
            &original_path,
            Some(&fx.tok_owner),
            Some(json!({"anchor": root.anchor, "expectedPlacementRevision": 1})),
            Some(&format!("original-repin-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{original_value}");
    let original: PrismCommentPlacementDto = serde_json::from_value(original_value)?;
    assert_eq!(original.mapping_state, "exact");
    assert_eq!(original.anchor, root.anchor);

    // Editor placement is audited.
    {
        let mut tx = fx
            .migrator
            .begin_tenant(fx.tenant_a, Some(fx.owner))
            .await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_events \
             WHERE tenant_id = $1 AND resource_id = $2 \
               AND action = 'prism.comment.placement.updated'",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert!(count >= 3, "placement edits must be audited, got {count}");
    }

    // Cross-tenant and viewer failures have owner positive controls.
    let (status, value) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_id}/comments"),
            Some(&fx.tok_outsider),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    let (status, value) = fx
        .call(
            Method::PUT,
            &placement_path,
            Some(&fx.tok_outsider),
            Some(json!({"anchor": v2_anchor, "expectedPlacementRevision": 2})),
            Some(&format!("outsider-repin-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    let viewer_list = fx.list_comments(prism_id, &fx.tok_viewer, "").await?;
    assert_eq!(viewer_list.data.len(), 1);
    assert_eq!(
        viewer_list.data.first().map(|c| c.placements.len()),
        Some(2)
    );

    // Invite is pinned to version 1 even though v2 is current and has a placement.
    let guest_email = "guest-motion@external.example";
    let invite_token = fx.invite(prism_id, guest_email, Some(1)).await?;
    let invite_path = format!("/s/invite/{invite_token}/comments");
    let (status, list_value) = fx.call(Method::GET, &invite_path, None, None, None).await?;
    assert_eq!(status, StatusCode::OK, "{list_value}");
    let guest_list: PrismCommentsResponse = serde_json::from_value(list_value.clone())?;
    let guest_root = guest_list
        .data
        .iter()
        .find(|c| c.id == root.id)
        .ok_or("invited root missing")?;
    assert_eq!(guest_root.version, 1);
    assert!(guest_root.author_user_id.is_none());
    assert!(guest_root.author_email.is_none());
    assert_eq!(guest_root.author_label, "Owner A");
    assert_eq!(guest_root.placements.len(), 1);
    let guest_placement = guest_root
        .placements
        .first()
        .ok_or("missing guest placement")?;
    assert_eq!(guest_placement.version, 1);
    assert_eq!(guest_placement.mapping_state, "exact");
    assert!(!list_value.to_string().contains(&fx.owner_email));

    // Guest posts a motion root validated against v1, keyed and replayed by Idempotency-Key.
    let guest_key = format!("guest-root-{}", Uuid::now_v7());
    let guest_payload = comment_body(&anchor, "guest review", None);
    let (status, guest_root_value) = fx
        .call(
            Method::POST,
            &invite_path,
            None,
            Some(guest_payload.clone()),
            Some(&guest_key),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{guest_root_value}");
    let guest_root: PrismCommentDto = serde_json::from_value(guest_root_value)?;
    assert_eq!(guest_root.version, 1);
    assert!(!guest_root.author_label.contains('@'));
    assert_eq!(guest_root.author_label, "Guest 1");
    assert_eq!(guest_root.author_email, None);
    assert!(guest_root.author_user_id.is_none());
    assert_eq!(guest_root.placements.len(), 1);
    assert_eq!(guest_root.placements.first().map(|p| p.version), Some(1));
    let (status, replay_value) = fx
        .call(
            Method::POST,
            &invite_path,
            None,
            Some(guest_payload),
            Some(&guest_key),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{replay_value}");
    assert_eq!(id(&replay_value)?, guest_root.id);
    let (status, value) = fx
        .call(
            Method::POST,
            &invite_path,
            None,
            Some(comment_body(&anchor, "no key", Some(1))),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "idempotency_key_required", "{value}");
    let (status, value) = fx
        .call(
            Method::POST,
            &invite_path,
            None,
            Some(comment_body(&anchor, "wrong version", Some(2))),
            Some(&format!("guest-v2-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");

    // Guest reply to a v1 root inherits anchor/version, bumps revision, and hides v2 roots.
    let v2_root = fx
        .create_motion_root_on(prism_id, &v2_anchor, "v2 root", 2)
        .await?;
    let guest_reply = json!({
        "body": "guest reply",
        "parentId": root.id,
    });
    let (status, value) = fx
        .call(
            Method::POST,
            &invite_path,
            None,
            Some(guest_reply.clone()),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "idempotency_key_required", "{value}");
    let guest_reply_key = format!("guest-reply-{}", Uuid::now_v7());
    let (status, reply_value) = fx
        .call(
            Method::POST,
            &invite_path,
            None,
            Some(guest_reply),
            Some(&guest_reply_key),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{reply_value}");
    let reply: PrismCommentDto = serde_json::from_value(reply_value)?;
    assert_eq!(reply.parent_id, Some(root.id));
    assert_eq!(reply.version, 1);
    assert_eq!(reply.anchor, root.anchor);
    assert_eq!(reply.revision, root.revision + 1);
    assert!(reply.author_user_id.is_none());
    assert_eq!(reply.author_email, None);
    assert!(!reply.author_label.contains('@'));

    // Ten concurrent invite replies also serialize on the root revision and lose no reply.
    let guest_barrier = std::sync::Arc::new(Barrier::new(10));
    let mut guest_tasks = JoinSet::new();
    for index in 0..10 {
        let app = fx.app.clone();
        let barrier = guest_barrier.clone();
        let path = invite_path.clone();
        let body = json!({
            "body": format!("guest concurrent {index}"),
            "parentId": guest_root.id,
        });
        guest_tasks.spawn(async move {
            barrier.wait().await;
            let outcome: Result<(StatusCode, Value), Box<dyn Error + Send + Sync>> = async {
                let request = Request::builder()
                    .method(Method::POST)
                    .uri(path)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(
                        "Idempotency-Key",
                        format!("gconcat-{index}-{}", Uuid::now_v7()),
                    )
                    .body(Body::from(body.to_string()))?;
                let response = app.oneshot(request).await?;
                let status = response.status();
                let bytes = response.into_body().collect().await?.to_bytes();
                let value: Value = serde_json::from_slice(&bytes)?;
                Ok((status, value))
            }
            .await;
            outcome.map_err(|err| err.to_string())
        });
    }
    while let Some(result) = guest_tasks.join_next().await {
        let joined = result.map_err(|err| -> Box<dyn Error> {
            Box::new(std::io::Error::other(err.to_string()))
        })?;
        let (status, value) =
            joined.map_err(|err| -> Box<dyn Error> { Box::new(std::io::Error::other(err)) })?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
    }
    let (status, list_value) = fx.call(Method::GET, &invite_path, None, None, None).await?;
    assert_eq!(status, StatusCode::OK, "{list_value}");
    let guest_list: PrismCommentsResponse = serde_json::from_value(list_value)?;
    let guest_root_after = guest_list
        .data
        .iter()
        .find(|c| c.id == guest_root.id)
        .ok_or("guest root missing")?;
    assert_eq!(guest_root_after.revision, guest_root.revision + 10);
    assert_eq!(
        guest_list
            .data
            .iter()
            .filter(|c| c.parent_id == Some(guest_root.id))
            .count(),
        10
    );

    let (status, value) = fx
        .call(
            Method::POST,
            &invite_path,
            None,
            Some(json!({
                "body": "reply to v2",
                "parentId": v2_root.id,
                "anchorKind": "motion",
            })),
            Some(&format!("guest-cross-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    let (status, list_value) = fx.call(Method::GET, &invite_path, None, None, None).await?;
    assert_eq!(status, StatusCode::OK, "{list_value}");
    let guest_list: PrismCommentsResponse = serde_json::from_value(list_value)?;
    assert!(guest_list.data.iter().all(|c| c.version == 1));
    assert!(!guest_list.data.iter().any(|c| c.id == v2_root.id));
    assert!(
        guest_list
            .data
            .iter()
            .all(|c| c.placements.iter().all(|p| p.version == 1))
    );

    // Member reads see both versions and placements; version filter narrows the page.
    let member = fx.list_comments(prism_id, &fx.tok_owner, "").await?;
    assert!(member.data.iter().any(|c| c.id == v2_root.id));
    assert_eq!(
        member
            .data
            .iter()
            .find(|c| c.id == root.id)
            .map(|c| c.placements.len()),
        Some(2)
    );
    let v2_only = fx
        .list_comments(prism_id, &fx.tok_owner, "version=2")
        .await?;
    assert!(v2_only.data.iter().all(|c| c.version == 2));
    assert!(v2_only.data.iter().any(|c| c.id == v2_root.id));

    // Owner delete of a reply bumps the thread revision; owner delete of root removes it.
    let (status, _) = fx
        .call(
            Method::DELETE,
            &format!("/v1/prisms/{prism_id}/comments/{}", reply.id),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let after_delete = fx
        .list_comments(prism_id, &fx.tok_owner, "")
        .await?
        .data
        .into_iter()
        .find(|c| c.id == root.id)
        .ok_or("root missing")?;
    assert_eq!(after_delete.revision, reply.revision + 1);
    let (status, _) = fx
        .call(
            Method::DELETE,
            &format!("/v1/prisms/{prism_id}/comments/{}", v2_root.id),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        !fx.list_comments(prism_id, &fx.tok_owner, "")
            .await?
            .data
            .iter()
            .any(|c| c.id == v2_root.id)
    );
    Ok(())
}
