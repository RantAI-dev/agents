//! M09: Motion review access boundary: invite version pin, sanitized authors, tenancy, stills
//! and poster authorization, and deleted-prism 404s (every negative has an owner positive).
use crate::common::*;
use crate::motion_proof_support::{proof_golden, proof_scene, proof_script};

#[path = "motion_proof_boundary.rs"]
mod proof_boundary;

use std::collections::BTreeMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_prism::{
    ValidateOptions, generate_public_share_token, motion_build_key, motion_design_revision,
    motion_media_manifest_sha256, motion_poster_object_key, motion_still_object_key,
    validate_scene,
};
use agents_server::routes_prisms_billing::dto::{PrismCommentDto, PrismCommentsResponse};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use base64::Engine as _;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

struct Fx {
    app: Router,
    pool: DbPool,
    tenant: TenantId,
    owner: UserId,
    viewer: UserId,
    owner_email: String,
    tok_owner: String,
    tok_viewer: String,
    tok_outsider: String,
    storage_root: PathBuf,
}

const CANARY_LAYER_ID: &str = "layer-f01-private-canary";
const SOURCE_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEUlEQVR4nGP4z8DwH4QZYAwAR8oH+WdZbrcAAAAASUVORK5CYII=";
const OTHER_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEUlEQVR4nGPgEpH7D8IMMAYAJowE7aLIR4MAAAAASUVORK5CYII=";

fn scene(background: &str) -> Value {
    scene_with_photo_layer(background, "photo")
}

fn scene_with_photo_layer(background: &str, photo_layer_id: &str) -> Value {
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": background, "seed": 819,
        "assets": [{
            "id": "pack", "fileId": "00000000-0000-4000-8000-000000000001",
            "hash": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "mime": "image/png", "bytes": 20480, "width": 800, "height": 1200
        }],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [{
                "id": photo_layer_id, "type": "image", "name": "Photo", "z": 1,
                "inFrame": 0, "outFrameExclusive": 90, "box": [1200, 200, 300, 300],
                "asset": "pack"
            }, {
                "id": "dot", "type": "shape", "name": "Dot", "z": 2,
                "inFrame": 0, "outFrameExclusive": 90, "box": [100, 100, 100, 100],
                "shape": "ellipse", "fill": "#ff8a00"
            }]
        }]
    })
}

fn photo_anchor() -> Value {
    json!({
        "schema": 1, "sceneId": "reveal", "startFrame": 10, "endFrameExclusive": 11,
        "referenceFrame": 10, "sceneOffsetFrames": 10, "fps": 30,
        "target": {
            "type": "layer", "layerId": "photo", "local": [0.5, 0.5],
            "stage": [1350.0 / 1920.0, 350.0 / 1080.0]
        }
    })
}

fn comment_body(anchor: &Value, body: &str, version: i32) -> Value {
    json!({
        "version": version, "anchorKind": "motion", "anchor": anchor, "body": body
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
        let other_tenant = TenantId::new();
        let owner = UserId::new();
        let viewer = UserId::new();
        let outsider = UserId::new();
        let owner_email = format!("owner-{}@motion-access.local", owner.as_uuid().simple());
        sqlx::query(
            "INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Access A'), ($3, $4, 'Access B')",
        )
        .bind(tenant.as_uuid())
        .bind(format!("access-a-{}", tenant.as_uuid().simple()))
        .bind(other_tenant.as_uuid())
        .bind(format!("access-b-{}", other_tenant.as_uuid().simple()))
        .execute(migrator.raw_pool())
        .await?;
        sqlx::query(
            "INSERT INTO users (id, email, display_name) \
             VALUES ($1, $2, 'Owner A'), ($3, $4, 'Viewer A'), ($5, $6, 'Outsider B')",
        )
        .bind(owner.as_uuid())
        .bind(&owner_email)
        .bind(viewer.as_uuid())
        .bind(format!(
            "viewer-{}@motion-access.local",
            viewer.as_uuid().simple()
        ))
        .bind(outsider.as_uuid())
        .bind(format!(
            "outsider-{}@motion-access.local",
            outsider.as_uuid().simple()
        ))
        .execute(migrator.raw_pool())
        .await?;
        for (tid, uid, role, name, perms) in [
            (tenant, owner, "admin", "Admin", "ARRAY['*']"),
            (tenant, viewer, "member", "Member", "ARRAY['prism.view']"),
            (other_tenant, outsider, "admin", "Admin", "ARRAY['*']"),
        ] {
            let mut tx = migrator.begin_tenant(tid, Some(uid)).await?;
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
                 VALUES ($1, $2, $3, $4, 'active')",
            )
            .bind(Uuid::now_v7())
            .bind(tid.as_uuid())
            .bind(uid.as_uuid())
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
                .bind(tid.as_uuid())
                .bind(role)
                .bind(name)
                .execute(tx.conn())
                .await?;
            sqlx::query(
                "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(tid.as_uuid())
            .bind(uid.as_uuid())
            .bind(role_id)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let tok_owner =
            SessionService::issue_bearer_session(&pool, tenant, owner, ClientKind::Mobile, "owner")
                .await?
                .access_token;
        let tok_viewer = SessionService::issue_bearer_session(
            &pool,
            tenant,
            viewer,
            ClientKind::Mobile,
            "viewer",
        )
        .await?
        .access_token;
        let tok_outsider = SessionService::issue_bearer_session(
            &pool,
            other_tenant,
            outsider,
            ClientKind::Mobile,
            "outsider",
        )
        .await?
        .access_token;
        {
            let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
            sqlx::query(
                "INSERT INTO chat_attachments \
                   (id, tenant_id, user_id, filename, mime_type, kind, byte_size, sha256, \
                    object_key, extracted_text, page_count, visual_page_keys, is_incognito) \
                 VALUES ('00000000-0000-4000-8000-000000000001', $1, $2, 'pack.png', \
                         'image/png', 'image', 20480, $3, 'seed/pack.png', '', 1, '[]', false)",
            )
            .bind(tenant.as_uuid())
            .bind(owner.as_uuid())
            .bind("a".repeat(64))
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let storage_root =
            std::env::temp_dir().join(format!("motion-access-store-{}", Uuid::now_v7()));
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
            viewer,
            owner_email,
            tok_owner,
            tok_viewer,
            tok_outsider,
            storage_root,
        }))
    }

    async fn raw(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
        idem: Option<&str>,
    ) -> Result<axum::response::Response, Box<dyn Error>> {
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
        Ok(self
            .app
            .clone()
            .oneshot(builder.body(Body::from(bytes))?)
            .await?)
    }

    async fn call(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
        idem: Option<&str>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let response = self.raw(method, uri, token, body, idem).await?;
        let status = response.status();
        let bytes = response.into_body().collect().await?.to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, value))
    }

    async fn fetch_media(
        &self,
        uri: &str,
        token: Option<&str>,
    ) -> Result<(StatusCode, HeaderMap, Vec<u8>), Box<dyn Error>> {
        let response = self.raw(Method::GET, uri, token, None, None).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await?.to_bytes().to_vec();
        Ok((status, headers, bytes))
    }

    async fn create_prism_of_kind(
        &self,
        kind: &str,
        title: &str,
        entry_file: &str,
        body: &str,
    ) -> Result<Uuid, Box<dyn Error>> {
        let (status, value) = self
            .call(
                Method::POST,
                "/v1/prisms",
                Some(&self.tok_owner),
                Some(json!({
                    "kind": kind, "title": title, "entryFile": entry_file,
                    "bodyContent": body, "files": []
                })),
                Some(&format!("access-create-{}", Uuid::now_v7())),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        id(&value)
    }

    async fn create_prism(&self) -> Result<Uuid, Box<dyn Error>> {
        self.create_prism_of_kind(
            "motion",
            "Access Film",
            "motion.json",
            &scene("#ffd382").to_string(),
        )
        .await
    }

    async fn add_version(&self, prism_id: Uuid, background: &str) -> Result<(), Box<dyn Error>> {
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/versions"),
                Some(&self.tok_owner),
                Some(json!({
                    "expectedBaseVersion": 1,
                    "bodyContent": scene(background).to_string()
                })),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(())
    }

    async fn post_owner_root(
        &self,
        prism_id: Uuid,
        body: &str,
        version: i32,
    ) -> Result<PrismCommentDto, Box<dyn Error>> {
        let key = format!("root-{}-{version}", Uuid::now_v7());
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/comments"),
                Some(&self.tok_owner),
                Some(comment_body(&photo_anchor(), body, version)),
                Some(&key),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        Ok(serde_json::from_value(value)?)
    }

    async fn grant(&self, prism_id: Uuid, body: Value) -> Result<Value, Box<dyn Error>> {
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
        Ok(value)
    }

    async fn invite(
        &self,
        prism_id: Uuid,
        email: &str,
        version: i32,
    ) -> Result<String, Box<dyn Error>> {
        let value = self
            .grant(
                prism_id,
                json!({
                    "principalKind": "user", "email": email,
                    "accessLevel": "view", "version": version
                }),
            )
            .await?;
        let url = value
            .get("inviteUrl")
            .and_then(Value::as_str)
            .ok_or("inviteUrl")?;
        Ok(url
            .rsplit("/s/invite/")
            .next()
            .filter(|token| !token.is_empty())
            .ok_or("token")?
            .to_owned())
    }

    async fn wait_artifact_settled(
        &self,
        prism_id: Uuid,
        version: i32,
    ) -> Result<(), Box<dyn Error>> {
        for _ in 0..100 {
            let mut tx = self
                .pool
                .begin_tenant(self.tenant, Some(self.owner))
                .await?;
            let state: Option<String> = sqlx::query_scalar(
                "SELECT state FROM prism_motion_artifacts \
                 WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
            )
            .bind(self.tenant.as_uuid())
            .bind(prism_id)
            .bind(version)
            .fetch_optional(tx.conn())
            .await?;
            tx.commit().await?;
            match state.as_deref() {
                Some("rendering") | None => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                _ => return Ok(()),
            }
        }
        Ok(())
    }

    async fn seed_version_media(
        &self,
        prism_id: Uuid,
        version: i32,
        still_bytes: &[u8],
        poster_bytes: &[u8],
    ) -> Result<(String, String), Box<dyn Error>> {
        self.wait_artifact_settled(prism_id, version).await?;
        let still_sha = sha256_hex(still_bytes);
        let poster_sha = sha256_hex(poster_bytes);
        let tenant_text = self.tenant.as_uuid().to_string();
        for (key, bytes) in [
            (
                motion_still_object_key(&tenant_text, &still_sha),
                still_bytes,
            ),
            (
                motion_poster_object_key(&tenant_text, &poster_sha),
                poster_bytes,
            ),
        ] {
            let path = self.storage_root.join(&key);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, bytes)?;
        }
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner))
            .await?;
        let (body_content, content_sha, design_snapshot): (String, String, Option<Value>) =
            sqlx::query_as(
                "SELECT body_content, content_sha256, design_snapshot_json FROM prism_versions \
                 WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
            )
            .bind(self.tenant.as_uuid())
            .bind(prism_id)
            .bind(version)
            .fetch_one(tx.conn())
            .await?;
        let scene = validate_scene(body_content.as_bytes(), ValidateOptions { max_schema: 2 })?;
        let still_hashes: BTreeMap<String, String> = scene
            .assets
            .iter()
            .map(|asset| (asset.id.clone(), still_sha.clone()))
            .collect();
        let font_manifest = agents_motion::font_manifest_hash();
        let media_sha = motion_media_manifest_sha256(&still_hashes);
        let build_key = motion_build_key(
            body_content.as_bytes(),
            &scene.assets,
            &still_hashes,
            &font_manifest,
            &motion_design_revision(design_snapshot.as_ref()),
            agents_motion::ENGINE_FINGERPRINT,
        );
        let (still_width, still_height) = scene
            .assets
            .iter()
            .find(|asset| asset.id == "pack")
            .map_or((800_i64, 1200_i64), |asset| {
                (i64::from(asset.width), i64::from(asset.height))
            });
        sqlx::query(
            "INSERT INTO prism_motion_stills \
               (tenant_id, prism_id, version, asset_id, source_sha256, sha256, width, \
                height, byte_size, updated_at) \
             VALUES ($1, $2, $3, 'pack', 'sha256:seed', $4, $6, $7, $5, now()) \
             ON CONFLICT (tenant_id, prism_id, version, asset_id) DO UPDATE SET \
               sha256 = EXCLUDED.sha256, width = EXCLUDED.width, height = EXCLUDED.height, \
               byte_size = EXCLUDED.byte_size, updated_at = now()",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .bind(&still_sha)
        .bind(i64::try_from(still_bytes.len()).unwrap_or(0))
        .bind(still_width)
        .bind(still_height)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_motion_artifacts \
               (tenant_id, prism_id, version, state, source_sha256, build_key, \
                poster_sha256, poster_width, poster_height, engine_fingerprint, \
                font_manifest_hash, normalized_media_sha256, updated_at) \
             VALUES ($1, $2, $3, 'ready', $4, $5, $6, 1280, 720, $7, $8, $9, now()) \
             ON CONFLICT (tenant_id, prism_id, version) DO UPDATE SET \
               state = 'ready', source_sha256 = EXCLUDED.source_sha256, \
               build_key = EXCLUDED.build_key, poster_sha256 = EXCLUDED.poster_sha256, \
               poster_width = 1280, poster_height = 720, \
               engine_fingerprint = EXCLUDED.engine_fingerprint, \
               font_manifest_hash = EXCLUDED.font_manifest_hash, \
               normalized_media_sha256 = EXCLUDED.normalized_media_sha256, \
               error_code = NULL, updated_at = now()",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .bind(&content_sha)
        .bind(&build_key)
        .bind(&poster_sha)
        .bind(agents_motion::ENGINE_FINGERPRINT)
        .bind(&font_manifest)
        .bind(&media_sha)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok((still_sha, poster_sha))
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

fn poster_png(version: i32) -> Result<Vec<u8>, Box<dyn Error>> {
    let name = if version == 1 {
        "sola-f000.png"
    } else {
        "sola-f247.png"
    };
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../agents-motion/tests/golden")
        .join(name);
    Ok(std::fs::read(path)?)
}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> &str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
}

fn error_code(value: &Value) -> &str {
    value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or("")
}

#[tokio::test]
async fn motion_review_access_boundary_keeps_versions_and_tenants_apart()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism().await?;
    let root_v1 = fx.post_owner_root(prism_id, "owner v1 root", 1).await?;
    fx.add_version(prism_id, "#ffe0a0").await?;
    let root_v2 = fx.post_owner_root(prism_id, "owner v2 root", 2).await?;
    fx.grant(
        prism_id,
        json!({"principalKind": "user", "principalId": fx.viewer.as_uuid(), "accessLevel": "view"}),
    )
    .await?;

    // Post-commit mapping created the v2 placement for the open v1 root.
    let (status, value) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_id}/comments"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let owner_list: PrismCommentsResponse = serde_json::from_value(value)?;
    let mapped_root = owner_list
        .data
        .iter()
        .find(|comment| comment.id == root_v1.id)
        .ok_or("owner v1 root missing")?;
    assert_eq!(mapped_root.author_user_id, Some(fx.owner.as_uuid()));
    assert!(mapped_root.data_has_v2_placement());
    assert!(
        owner_list
            .data
            .iter()
            .any(|comment| comment.id == root_v2.id)
    );

    let poster_v1 = poster_png(1)?;
    let poster_v2 = poster_png(2)?;
    fx.seed_version_media(prism_id, 1, b"still-v1", &poster_v1)
        .await?;
    fx.seed_version_media(prism_id, 2, b"still-v2", &poster_v2)
        .await?;

    // Owner + viewer readable media on both versions; other tenant gets 404.
    for (version, still, poster) in [
        (1, b"still-v1".as_slice(), poster_v1.as_slice()),
        (2, b"still-v2".as_slice(), poster_v2.as_slice()),
    ] {
        let (status, headers, bytes) = fx
            .fetch_media(
                &format!("/v1/prisms/{prism_id}/versions/{version}/motion/stills/pack"),
                Some(&fx.tok_owner),
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, still);
        assert_eq!(header_str(&headers, header::CONTENT_TYPE), "image/png");
        assert_eq!(
            header_str(&headers, header::CACHE_CONTROL),
            "private, max-age=604800"
        );
        let (status, _, bytes) = fx
            .fetch_media(
                &format!("/v1/prisms/{prism_id}/versions/{version}/motion/stills/pack"),
                Some(&fx.tok_viewer),
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, still);
        let (status, headers, bytes) = fx
            .fetch_media(
                &format!("/v1/prisms/{prism_id}/versions/{version}/motion/poster"),
                Some(&fx.tok_owner),
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, poster);
        assert_eq!(header_str(&headers, header::CONTENT_TYPE), "image/png");
        assert_eq!(
            header_str(&headers, header::CACHE_CONTROL),
            "private, max-age=604800"
        );
        let (status, _, bytes) = fx
            .fetch_media(
                &format!("/v1/prisms/{prism_id}/versions/{version}/motion/poster"),
                Some(&fx.tok_viewer),
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, poster);
        // Version-bound confirmed frame still (frame 0 is the rendered poster).
        for token in [&fx.tok_owner, &fx.tok_viewer] {
            let (status, frame_headers, frame_bytes) = fx
                .fetch_media(
                    &format!("/v1/prisms/{prism_id}/versions/{version}/motion/frames/0"),
                    Some(token),
                )
                .await?;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(frame_bytes, poster);
            assert_eq!(
                header_str(&frame_headers, header::CONTENT_TYPE),
                "image/png"
            );
            assert_eq!(
                header_str(&frame_headers, header::CACHE_CONTROL),
                "private, max-age=604800"
            );
            assert_eq!(
                header_str(
                    &frame_headers,
                    axum::http::HeaderName::from_static("x-motion-version")
                ),
                version.to_string()
            );
            assert_eq!(
                header_str(
                    &frame_headers,
                    axum::http::HeaderName::from_static("x-motion-frame")
                ),
                "0"
            );
            assert_eq!(
                header_str(
                    &frame_headers,
                    axum::http::HeaderName::from_static("x-motion-engine-fingerprint")
                ),
                agents_motion::ENGINE_FINGERPRINT
            );
        }
    }
    // Same-tenant RBAC: a viewer without a grant on this Prism gets 404 even though a
    // confirmed frame still exists; the owner positive control reads the same bytes.
    let ungranted_prism = fx.create_prism().await?;
    fx.seed_version_media(ungranted_prism, 1, b"still-v1", &poster_v1)
        .await?;
    let ungranted_frame = format!("/v1/prisms/{ungranted_prism}/versions/1/motion/frames/0");
    let (status, _, _) = fx
        .fetch_media(&ungranted_frame, Some(&fx.tok_viewer))
        .await?;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "ungranted viewer frame still"
    );
    let (status, headers, bytes) = fx
        .fetch_media(&ungranted_frame, Some(&fx.tok_owner))
        .await?;
    assert_eq!(status, StatusCode::OK, "owner positive frame still");
    assert_eq!(bytes, poster_v1);
    assert_eq!(header_str(&headers, header::CONTENT_TYPE), "image/png");
    let (status, _, _) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/1/motion/stills/pack"),
            Some(&fx.tok_outsider),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/1/motion/poster"),
            Some(&fx.tok_outsider),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/1/motion/frames/0"),
            Some(&fx.tok_outsider),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "cross-tenant frame still");
    let (status, _, _) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/1/motion/frames/1"),
            Some(&fx.tok_owner),
        )
        .await?;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "unconfirmed frame has no still"
    );
    let (status, _, _) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/1/motion/stills/unknown"),
            Some(&fx.tok_owner),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/99/motion/poster"),
            Some(&fx.tok_owner),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/99/motion/frames/0"),
            Some(&fx.tok_owner),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Other tenant comments 404, owner positive already above.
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

    // Invites are pinned to their own version and sanitize workspace authors.
    let guest_v1 = format!("guest-v1-{}@external.example", Uuid::now_v7().simple());
    let guest_v2 = format!("guest-v2-{}@external.example", Uuid::now_v7().simple());
    let token_v1 = fx.invite(prism_id, &guest_v1, 1).await?;
    let token_v2 = fx.invite(prism_id, &guest_v2, 2).await?;
    let comments_v1 = format!("/s/invite/{token_v1}/comments");
    let (status, value) = fx.call(Method::GET, &comments_v1, None, None, None).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert!(!value.to_string().contains(&fx.owner_email));
    let guest_list: PrismCommentsResponse = serde_json::from_value(value)?;
    assert!(guest_list.data.iter().all(|comment| comment.version == 1));
    assert!(
        guest_list
            .data
            .iter()
            .all(|comment| comment.placements.iter().all(|p| p.version == 1))
    );
    assert!(
        guest_list
            .data
            .iter()
            .any(|comment| comment.id == root_v1.id)
    );
    assert!(
        !guest_list
            .data
            .iter()
            .any(|comment| comment.id == root_v2.id)
    );
    let visible_root = guest_list
        .data
        .iter()
        .find(|comment| comment.id == root_v1.id)
        .ok_or("invited root missing")?;
    assert_eq!(visible_root.author_user_id, None);
    assert_eq!(visible_root.author_email, None);
    assert_eq!(visible_root.author_label, "Owner A");

    let (status, value) = fx
        .call(
            Method::GET,
            &format!("{comments_v1}?version=2"),
            None,
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    let (status, value) = fx
        .call(
            Method::GET,
            &format!("{comments_v1}?version=1"),
            None,
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");

    // Guest can post and replay on the invited version, never another.
    let guest_key = format!("guest-{}", Uuid::now_v7());
    let guest_payload = comment_body(&photo_anchor(), "guest v1 note", 1);
    let (status, value) = fx
        .call(
            Method::POST,
            &comments_v1,
            None,
            Some(guest_payload.clone()),
            Some(&guest_key),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    assert!(!value.to_string().contains(&guest_v1));
    let guest_root: PrismCommentDto = serde_json::from_value(value)?;
    assert_eq!(guest_root.version, 1);
    assert_eq!(guest_root.author_user_id, None);
    assert!(!guest_root.author_label.contains('@'));
    assert_eq!(guest_root.author_label, "Guest 1");
    assert_eq!(guest_root.author_email, None);
    assert_eq!(guest_root.placements.len(), 1);
    let (status, replay) = fx
        .call(
            Method::POST,
            &comments_v1,
            None,
            Some(guest_payload),
            Some(&guest_key),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{replay}");
    assert_eq!(id(&replay)?, guest_root.id);
    let (status, value) = fx
        .call(
            Method::POST,
            &comments_v1,
            None,
            Some(comment_body(&photo_anchor(), "wrong version", 2)),
            Some(&format!("wrong-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "invalid_request", "{value}");
    let (status, value) = fx
        .call(
            Method::POST,
            &comments_v1,
            None,
            Some(json!({"body": "reply to v2 root", "parentId": root_v2.id})),
            Some(&format!("cross-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    let comments_v2 = format!("/s/invite/{token_v2}/comments");
    let (status, value) = fx
        .call(
            Method::POST,
            &comments_v2,
            None,
            Some(comment_body(&photo_anchor(), "guest v2 note", 2)),
            Some(&format!("guest-v2-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{value}");

    // Invite media is pinned to the invited version, and invalid tokens are 404.
    for (token, still, poster) in [
        (&token_v1, b"still-v1".as_slice(), poster_v1.as_slice()),
        (&token_v2, b"still-v2".as_slice(), poster_v2.as_slice()),
    ] {
        let (status, headers, bytes) = fx
            .fetch_media(&format!("/s/invite/{token}/motion/stills/pack"), None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, still);
        assert_eq!(
            header_str(&headers, header::CACHE_CONTROL),
            "private, max-age=604800"
        );
        let (status, _, bytes) = fx
            .fetch_media(&format!("/s/invite/{token}/motion/poster"), None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, poster);
        let (status, frame_headers, bytes) = fx
            .fetch_media(&format!("/s/invite/{token}/motion/frames/0"), None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, poster);
        assert_eq!(
            header_str(
                &frame_headers,
                axum::http::HeaderName::from_static("x-motion-version")
            ),
            if token == &token_v1 { "1" } else { "2" }
        );
        assert_eq!(
            header_str(
                &frame_headers,
                axum::http::HeaderName::from_static("x-motion-frame")
            ),
            "0"
        );
    }
    let (status, _, _) = fx
        .fetch_media(&format!("/s/invite/{token_v1}/motion/stills/unknown"), None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = fx
        .fetch_media(&format!("/s/invite/{token_v1}/motion/frames/1"), None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A Motion invite reads its own version's scene and nothing newer, and its link opens the
    // web review page with the token in the fragment.
    for (token, version, email) in [(&token_v1, 1, &guest_v1), (&token_v2, 2, &guest_v2)] {
        let (status, value) = fx
            .call(
                Method::GET,
                &format!("/s/invite/{token}/motion"),
                None,
                None,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value.get("version"), Some(&json!(version)), "{value}");
        assert_eq!(value.get("invitedEmail"), Some(&json!(email)), "{value}");
        let body = value
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let scene: Value = serde_json::from_str(body)?;
        assert!(scene.get("scenes").is_some(), "{scene}");
        assert!(value.get("prismId").is_none(), "{value}");
        let shell = fx
            .raw(Method::GET, &format!("/s/invite/{token}"), None, None, None)
            .await?;
        assert_eq!(shell.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            header_str(shell.headers(), header::LOCATION),
            format!("/review#{token}")
        );
        assert_eq!(
            header_str(shell.headers(), header::CACHE_CONTROL),
            "no-store"
        );
    }
    for path in [
        "/s/invite/not-a-real-token/motion/stills/pack".to_owned(),
        "/s/invite/not-a-real-token/motion/poster".to_owned(),
        "/s/invite/not-a-real-token/motion/frames/0".to_owned(),
        "/s/invite/not-a-real-token/comments".to_owned(),
        "/s/invite/not-a-real-token/motion".to_owned(),
    ] {
        let (status, _) = fx.call(Method::GET, &path, None, None, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }

    // Owner positive media before deletion; every path 404s once the Prism is deleted.
    let (status, _, bytes) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/1/motion/stills/pack"),
            Some(&fx.tok_owner),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"still-v1");
    let (status, value) = fx
        .call(
            Method::DELETE,
            &format!("/v1/prisms/{prism_id}"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{value}");
    for (path, token) in [
        (
            format!("/v1/prisms/{prism_id}/comments"),
            Some(fx.tok_owner.as_str()),
        ),
        (
            format!("/v1/prisms/{prism_id}/versions/1/motion/stills/pack"),
            Some(fx.tok_owner.as_str()),
        ),
        (
            format!("/v1/prisms/{prism_id}/versions/1/motion/poster"),
            Some(fx.tok_owner.as_str()),
        ),
        (
            format!("/v1/prisms/{prism_id}/versions/1/motion/frames/0"),
            Some(fx.tok_owner.as_str()),
        ),
        (comments_v1.clone(), None),
        (format!("/s/invite/{token_v1}/motion/stills/pack"), None),
        (format!("/s/invite/{token_v1}/motion/poster"), None),
        (format!("/s/invite/{token_v1}/motion/frames/0"), None),
        (format!("/s/invite/{token_v1}/motion"), None),
    ] {
        let (status, value) = fx.call(Method::GET, &path, token, None, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {value}");
    }
    Ok(())
}

#[tokio::test]
async fn motion_public_link_issuance_is_refused() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism().await?;
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/public-links"),
            Some(&fx.tok_owner),
            Some(json!({})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(error_code(&value), "conflict", "{value}");
    assert_eq!(
        value.pointer("/error/message").and_then(Value::as_str),
        Some("Public links aren't available for Motion yet. Invite people instead."),
        "{value}"
    );
    Ok(())
}

#[tokio::test]
async fn motion_legacy_public_link_serves_404_without_scene_bytes() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let body = scene_with_photo_layer("#ffd382", CANARY_LAYER_ID).to_string();
    let prism_id = fx
        .create_prism_of_kind("motion", "Legacy Motion Share", "motion.json", &body)
        .await?;
    let (token, hash) = generate_public_share_token();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "SELECT create_prism_public_link_for_app($1, $2, $3, now() + interval '1 day')",
        )
        .bind(hash.as_slice())
        .bind(prism_id)
        .bind(1_i32)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let root = format!("/s/{token}");
    for path in [
        root.clone(),
        format!("/s/{token}/raw"),
        format!("/s/{token}/comments"),
        format!("/s/{token}/motion"),
        format!("/s/{token}/motion/poster"),
        format!("/s/{token}/motion/stills/pack"),
    ] {
        let (status, _, bytes) = fx.fetch_media(&path, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains(CANARY_LAYER_ID), "{path}: leaked layer id");
        assert!(!text.contains("\"scenes\""), "{path}: leaked scene source");
        if path == root {
            assert!(bytes.is_empty(), "{path}: expected no body content");
        }
    }
    Ok(())
}

#[tokio::test]
async fn motion_render_fallback_never_serves_scene_source() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let body = scene_with_photo_layer("#ffd382", CANARY_LAYER_ID).to_string();
    let prism_id = fx
        .create_prism_of_kind("motion", "No Fallback", "motion.json", &body)
        .await?;
    let (status, _, bytes) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/1/render"),
            Some(&fx.tok_owner),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains(CANARY_LAYER_ID), "leaked layer id");
    assert!(!text.contains("\"scenes\""), "leaked scene source");
    Ok(())
}

#[tokio::test]
async fn document_public_link_still_issues_and_serves_content() -> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let body = "<main><h1>F01 document control</h1></main>";
    let prism_id = fx
        .create_prism_of_kind("html", "Public Document", "index.html", body)
        .await?;
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/public-links"),
            Some(&fx.tok_owner),
            Some(json!({})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let token = value
        .get("token")
        .and_then(Value::as_str)
        .ok_or("public link token missing")?;
    let (status, _, bytes) = fx.fetch_media(&format!("/s/{token}"), None).await?;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("F01 document control"), "{text}");
    Ok(())
}

trait PlacementCheck {
    fn data_has_v2_placement(&self) -> bool;
}

impl PlacementCheck for PrismCommentDto {
    fn data_has_v2_placement(&self) -> bool {
        self.placements
            .iter()
            .any(|placement| placement.version == 2)
    }
}

#[tokio::test]
async fn motion_invite_projection_aliases_guests_masks_members_and_hides_later_versions()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism().await?;
    fx.add_version(prism_id, "#ffe0a0").await?;
    fx.grant(
        prism_id,
        json!({"principalKind": "user", "principalId": fx.viewer.as_uuid(), "accessLevel": "view"}),
    )
    .await?;
    // Empty member display names must not fall back to an email address.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query("UPDATE users SET display_name = '' WHERE id = $1")
            .bind(fx.viewer.as_uuid())
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let guest_v1 = format!("guest-one-{}@external.example", Uuid::now_v7().simple());
    let guest_v2 = format!("guest-two-{}@external.example", Uuid::now_v7().simple());
    let token_v1 = fx.invite(prism_id, &guest_v1, 1).await?;
    let token_v2 = fx.invite(prism_id, &guest_v2, 1).await?;
    let invite_v1 = format!("/s/invite/{token_v1}/comments");
    let invite_v2 = format!("/s/invite/{token_v2}/comments");

    let owner_root = fx.post_owner_root(prism_id, "owner root", 1).await?;
    let (status, member_value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/comments"),
            Some(&fx.tok_viewer),
            Some(comment_body(&photo_anchor(), "member note", 1)),
            Some(&format!("member-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{member_value}");
    let (status, guest_root_value) = fx
        .call(
            Method::POST,
            &invite_v1,
            None,
            Some(comment_body(&photo_anchor(), "guest one note", 1)),
            Some(&format!("g1-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{guest_root_value}");
    let guest_root: PrismCommentDto = serde_json::from_value(guest_root_value)?;
    let (status, guest_reply_value) = fx
        .call(
            Method::POST,
            &invite_v2,
            None,
            Some(json!({"body": "guest two reply", "parentId": guest_root.id})),
            Some(&format!("g2-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{guest_reply_value}");

    // A resolution accepted on v2 must not leak the later version to a v1 invite.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_comments SET status = 'resolved', resolved_in_version = 2 \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .bind(guest_root.id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let (status, guest_list_value) = fx.call(Method::GET, &invite_v1, None, None, None).await?;
    assert_eq!(status, StatusCode::OK, "{guest_list_value}");
    let text = guest_list_value.to_string();
    for forbidden in [
        guest_v1.as_str(),
        guest_v2.as_str(),
        fx.owner_email.as_str(),
        "resolvedInVersion",
    ] {
        assert!(
            !text.contains(forbidden),
            "invite leaked {forbidden}: {text}"
        );
    }
    let guest_list: PrismCommentsResponse = serde_json::from_value(guest_list_value)?;
    let owner_row = guest_list
        .data
        .iter()
        .find(|comment| comment.id == owner_root.id)
        .ok_or("owner root missing")?;
    assert_eq!(owner_row.author_label, "Owner A");
    assert_eq!(owner_row.author_email, None);
    assert_eq!(owner_row.author_user_id, None);
    let member_row = guest_list
        .data
        .iter()
        .find(|comment| comment.body == "member note")
        .ok_or("member row missing")?;
    assert_eq!(member_row.author_label, "Workspace member");
    assert_eq!(member_row.author_email, None);
    let guest_root_row = guest_list
        .data
        .iter()
        .find(|comment| comment.id == guest_root.id)
        .ok_or("guest root missing")?;
    let guest_reply_row = guest_list
        .data
        .iter()
        .find(|comment| comment.body == "guest two reply")
        .ok_or("guest reply missing")?;
    assert!(guest_root_row.author_label.starts_with("Guest "));
    assert!(guest_reply_row.author_label.starts_with("Guest "));
    assert_ne!(guest_root_row.author_label, guest_reply_row.author_label);
    assert_eq!(guest_root_row.resolved_in_version, None);
    assert!(guest_list.data.iter().all(|comment| comment.version == 1));
    assert!(
        guest_list
            .data
            .iter()
            .all(|comment| comment.placements.iter().all(|p| p.version == 1))
    );

    // Owner positive control still sees the real resolution and member identity.
    let (status, owner_list_value) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_id}/comments"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{owner_list_value}");
    let owner_list: PrismCommentsResponse = serde_json::from_value(owner_list_value)?;
    let owner_member = owner_list
        .data
        .iter()
        .find(|comment| comment.body == "member note")
        .ok_or("owner member row missing")?;
    assert_eq!(owner_member.author_user_id, Some(fx.viewer.as_uuid()));
    assert_eq!(
        owner_member.author_email.as_deref(),
        Some(
            format!(
                "viewer-{}@motion-access.local",
                fx.viewer.as_uuid().simple()
            )
            .as_str()
        )
    );
    let owner_guest_root = owner_list
        .data
        .iter()
        .find(|comment| comment.id == guest_root.id)
        .ok_or("owner guest root missing")?;
    assert_eq!(owner_guest_root.resolved_in_version, Some(2));

    // Mutating the Prism title must not change the invite's version-safe title.
    let (status, updated) = fx
        .call(
            Method::PATCH,
            &format!("/v1/prisms/{prism_id}"),
            Some(&fx.tok_owner),
            Some(json!({"title": "Renamed after invite"})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let (status, scene) = fx
        .call(
            Method::GET,
            &format!("/s/invite/{token_v1}/motion"),
            None,
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{scene}");
    assert_eq!(
        scene.get("title").and_then(Value::as_str),
        Some("Motion review")
    );
    Ok(())
}

#[tokio::test]
async fn motion_stills_revalidate_live_file_lifecycle_for_members_and_invites()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.create_prism().await?;
    let poster_v1 = poster_png(1)?;
    fx.seed_version_media(prism_id, 1, b"still-v1", &poster_v1)
        .await?;
    let guest = format!("still-guest-{}@external.example", Uuid::now_v7().simple());
    let token = fx.invite(prism_id, &guest, 1).await?;
    let (status, _, bytes) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/1/motion/stills/pack"),
            Some(&fx.tok_owner),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"still-v1");
    let (status, _, bytes) = fx
        .fetch_media(&format!("/s/invite/{token}/motion/stills/pack"), None)
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"still-v1");
    for (uri, token) in [
        (
            format!("/v1/prisms/{prism_id}/versions/1/motion/frames/0"),
            Some(fx.tok_owner.as_str()),
        ),
        (format!("/s/invite/{token}/motion/frames/0"), None),
    ] {
        let (status, _, bytes) = fx.fetch_media(&uri, token).await?;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(bytes, poster_v1);
    }

    // Expiring the source attachment fails closed on the next member and invite fetch.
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
    for (uri, token) in [
        (
            format!("/v1/prisms/{prism_id}/versions/1/motion/stills/pack"),
            Some(fx.tok_owner.as_str()),
        ),
        (format!("/s/invite/{token}/motion/stills/pack"), None),
        (
            format!("/v1/prisms/{prism_id}/versions/1/motion/frames/0"),
            Some(fx.tok_owner.as_str()),
        ),
        (format!("/s/invite/{token}/motion/frames/0"), None),
    ] {
        let (status, _, _) = fx.fetch_media(&uri, token).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
    }
    // Restoring the lifecycle restores delivery (positive control).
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
    let (status, _, bytes) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/1/motion/stills/pack"),
            Some(&fx.tok_owner),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"still-v1");
    Ok(())
}

#[tokio::test]
async fn motion_creation_requires_idempotency_key_and_other_kinds_stay_optional()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let body = json!({
        "kind": "motion", "title": "Keyed Film", "entryFile": "motion.json",
        "bodyContent": scene("#ffd382").to_string(), "files": []
    });
    let (status, missing) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            Some(&fx.tok_owner),
            Some(body.clone()),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing}");
    assert_eq!(error_code(&missing), "idempotency_key_required");
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM prisms WHERE tenant_id = $1")
        .bind(fx.tenant.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    assert_eq!(rows, 0, "a refused creation must not leave a prism row");

    // Positive control: the same request with a key creates the Motion Prism.
    let key = format!("create-{}", Uuid::now_v7());
    let (status, created) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            Some(&fx.tok_owner),
            Some(body),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created.get("kind").and_then(Value::as_str), Some("motion"));

    // Non-motion Prism creation stays unchanged and needs no key.
    let html = json!({
        "kind": "html", "title": "Unkeyed HTML", "entryFile": "index.html",
        "bodyContent": "<h1>Hello</h1>", "files": []
    });
    let (status, created_html) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            Some(&fx.tok_owner),
            Some(html),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{created_html}");
    assert_eq!(
        created_html.get("kind").and_then(Value::as_str),
        Some("html")
    );
    Ok(())
}

#[tokio::test]
async fn direct_motion_creation_is_scoped_idempotent_and_json_errors_are_typed()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let key = format!("create-{}", Uuid::now_v7());
    let body = json!({
        "kind": "motion", "title": "Idempotent Film", "entryFile": "motion.json",
        "bodyContent": scene("#ffd382").to_string(), "files": []
    });
    let (status, first) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            Some(&fx.tok_owner),
            Some(body.clone()),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    let prism_id = id(&first)?;
    let (status, replay) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            Some(&fx.tok_owner),
            Some(body.clone()),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(
        id(&replay)?,
        prism_id,
        "replay returns the original identity"
    );
    let mut mutated = body;
    if let Some(map) = mutated.as_object_mut() {
        map.insert("title".to_owned(), json!("Different Film"));
    }
    let (status, conflict) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            Some(&fx.tok_owner),
            Some(mutated),
            Some(&key),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(error_code(&conflict), "idempotency_conflict");

    // Malformed JSON is a typed 400; an oversized envelope is a typed 413.
    let malformed = Request::builder()
        .method(Method::POST)
        .uri("/v1/prisms")
        .header(header::AUTHORIZATION, format!("Bearer {}", fx.tok_owner))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{not-json"))?;
    let response = fx.app.clone().oneshot(malformed).await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = response.into_body().collect().await?.to_bytes();
    let value: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(error_code(&value), "invalid_request");
    let oversized = json!({
        "kind": "motion", "title": "Too big", "entryFile": "motion.json",
        "bodyContent": "x".repeat(1_100_000), "files": []
    });
    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            Some(&fx.tok_owner),
            Some(oversized),
            Some(&format!("big-{}", Uuid::now_v7())),
        )
        .await?;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{value}");
    assert_eq!(error_code(&value), "payload_too_large");
    Ok(())
}

#[tokio::test]
async fn confirmed_frame_still_is_private_and_exact() -> Result<(), Box<dyn Error>> {
    if std::env::var("MOTION_PROOF_TEST_CHILD").ok().as_deref() != Some("1") {
        let Some(_) = Fx::new().await? else {
            return Ok(());
        };
        let dir = std::env::temp_dir().join(format!(
            "motion-proof-test-{}-{}",
            Uuid::now_v7().simple(),
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join("golden"))?;
        for name in ["sola-f072.png", "sola-f359.png", "sola-f000.png"] {
            std::fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR"))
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
        let output = tokio::process::Command::new(exe)
            .args(["confirmed_frame_still_is_private_and_exact", "--nocapture"])
            .env("MOTION_PROOF_TEST_CHILD", "1")
            .env("MOTION_PROOF_TEST_DIR", &dir)
            .env("MOTION_RENDER_BIN", &script)
            .env("MOTION_RENDER_SKIP_SELFTEST", "1")
            .env("MOTION_RENDER_TIMEOUT_MS", "10000")
            .output()
            .await?;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            output.status.success(),
            "proof child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }
    let dir = PathBuf::from(std::env::var("MOTION_PROOF_TEST_DIR")?);
    let log_path = dir.join("frames.log");
    let frames_logged = || -> usize {
        std::fs::read_to_string(&log_path)
            .map(|text| text.lines().filter(|line| !line.is_empty()).count())
            .unwrap_or(0)
    };
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx
        .create_prism_of_kind(
            "motion",
            "Proof Film",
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
    let (still_sha, poster_sha) = fx.seed_version_media(prism_id, 1, &still, &poster).await?;
    let golden_72 = proof_golden("sola-f072.png")?;
    let golden_359 = proof_golden("sola-f359.png")?;
    let tenant_text = fx.tenant.as_uuid().to_string();
    // Frame 0 reuses the verified poster and never spawns the child.
    for token in [&fx.tok_owner, &fx.tok_viewer] {
        let (status, headers, bytes) = fx
            .fetch_media(
                &format!("/v1/prisms/{prism_id}/versions/1/motion/frames/0"),
                Some(token),
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, poster, "frame zero must be the verified poster");
        assert_eq!(
            header_str(
                &headers,
                axum::http::HeaderName::from_static("x-motion-version")
            ),
            "1"
        );
        assert_eq!(
            header_str(
                &headers,
                axum::http::HeaderName::from_static("x-motion-frame")
            ),
            "0"
        );
        assert_eq!(
            header_str(
                &headers,
                axum::http::HeaderName::from_static("x-motion-engine-fingerprint")
            ),
            agents_motion::ENGINE_FINGERPRINT
        );
    }
    assert_eq!(frames_logged(), 0, "frame 0 must not run the child");
    // Requested in-range frames are rendered by the isolated child, not relabelled posters.
    for (frame, expected) in [(72_i64, golden_72.as_slice()), (359, golden_359.as_slice())] {
        let (status, headers, bytes) = fx
            .fetch_media(
                &format!("/v1/prisms/{prism_id}/versions/1/motion/frames/{frame}"),
                Some(&fx.tok_owner),
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, expected, "frame {frame} bytes");
        assert_eq!(
            header_str(
                &headers,
                axum::http::HeaderName::from_static("x-motion-frame")
            ),
            frame.to_string()
        );
        assert_eq!(
            header_str(
                &headers,
                axum::http::HeaderName::from_static("x-motion-engine-fingerprint")
            ),
            agents_motion::ENGINE_FINGERPRINT
        );
    }
    assert_eq!(frames_logged(), 2);
    // Negative and out-of-range indexes never spawn the child.
    for bad in ["-1", "360", "999"] {
        let (status, _, _) = fx
            .fetch_media(
                &format!("/v1/prisms/{prism_id}/versions/1/motion/frames/{bad}"),
                Some(&fx.tok_owner),
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "frame {bad}");
    }
    assert_eq!(frames_logged(), 2);
    // Unauthorized actors and public links get no proof bytes.
    let (status, _, _) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/1/motion/frames/72"),
            Some(&fx.tok_outsider),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (share_token, share_hash) = generate_public_share_token();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "SELECT create_prism_public_link_for_app($1, $2, $3, now() + interval '1 day')",
        )
        .bind(share_hash.as_slice())
        .bind(prism_id)
        .bind(1_i32)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, _, _) = fx
        .fetch_media(&format!("/s/{share_token}/motion/frames/72"), None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "no public frame route");
    // Invite tokens are pinned to their version; revoking the token denies fresh requests.
    let guest = format!("proof-guest-{}@external.example", Uuid::now_v7().simple());
    let token = fx.invite(prism_id, &guest, 1).await?;
    let (status, headers, bytes) = fx
        .fetch_media(&format!("/s/invite/{token}/motion/frames/72"), None)
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, golden_72);
    assert_eq!(
        header_str(
            &headers,
            axum::http::HeaderName::from_static("x-motion-frame")
        ),
        "72"
    );
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_email_invites SET status = 'revoked' \
             WHERE tenant_id = $1 AND prism_id = $2 AND email = $3",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .bind(&guest)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, _, _) = fx
        .fetch_media(&format!("/s/invite/{token}/motion/frames/72"), None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "revoked invite denied");
    let fresh_guest = format!("proof-fresh-{}@external.example", Uuid::now_v7().simple());
    let fresh = fx.invite(prism_id, &fresh_guest, 1).await?;
    let (status, _, bytes) = fx
        .fetch_media(&format!("/s/invite/{fresh}/motion/frames/72"), None)
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, golden_72);
    // Corrupted stored poster and still bytes fail closed; restoring bytes restores delivery.
    let poster_path = fx
        .storage_root
        .join(motion_poster_object_key(&tenant_text, &poster_sha));
    let still_path = fx
        .storage_root
        .join(motion_still_object_key(&tenant_text, &still_sha));
    let other = base64::engine::general_purpose::STANDARD.decode(OTHER_PNG_B64)?;
    let frame0_uri = format!("/v1/prisms/{prism_id}/versions/1/motion/frames/0");
    let frame72_uri = format!("/v1/prisms/{prism_id}/versions/1/motion/frames/72");
    for (path, original, replacement, uri, label) in [
        (
            &poster_path,
            poster.as_slice(),
            golden_72.as_slice(),
            &frame0_uri,
            "poster",
        ),
        (
            &still_path,
            still.as_slice(),
            other.as_slice(),
            &frame72_uri,
            "still",
        ),
    ] {
        std::fs::write(path, replacement)?;
        let (status, _, _) = fx.fetch_media(uri, Some(&fx.tok_owner)).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "corrupt {label} denied");
        std::fs::write(path, original)?;
        let (status, _, _) = fx.fetch_media(uri, Some(&fx.tok_owner)).await?;
        assert_eq!(status, StatusCode::OK, "restored {label}");
    }
    // A tampered build identity fails closed even with intact bytes.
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
        sqlx::query(
            "UPDATE prism_motion_artifacts SET build_key = repeat('0', 64) \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        build
    };
    let (status, _, _) = fx.fetch_media(&frame0_uri, Some(&fx.tok_owner)).await?;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "tampered build identity denied"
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
    let (status, _, bytes) = fx.fetch_media(&frame72_uri, Some(&fx.tok_owner)).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, golden_72);
    // Corrupted child bytes are never delivered; a valid rerender is the positive control.
    std::fs::write(dir.join("corrupt"), b"1")?;
    let (status, _, _) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/1/motion/frames/72"),
            Some(&fx.tok_owner),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "corrupt child PNG denied");
    std::fs::remove_file(dir.join("corrupt"))?;
    let (status, _, bytes) = fx
        .fetch_media(
            &format!("/v1/prisms/{prism_id}/versions/1/motion/frames/72"),
            Some(&fx.tok_owner),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, golden_72);
    // Concurrent proof renders are bounded by the server semaphore; all still succeed.
    std::fs::write(dir.join("slow"), b"1")?;
    std::fs::write(dir.join("active"), b"0")?;
    std::fs::write(dir.join("max"), b"0")?;
    let uri = format!("/v1/prisms/{prism_id}/versions/1/motion/frames/72");
    let (a, b, c, d) = tokio::join!(
        fx.fetch_media(&uri, Some(&fx.tok_owner)),
        fx.fetch_media(&uri, Some(&fx.tok_owner)),
        fx.fetch_media(&uri, Some(&fx.tok_owner)),
        fx.fetch_media(&uri, Some(&fx.tok_owner)),
    );
    for (status, _, bytes) in [a?, b?, c?, d?] {
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, golden_72);
    }
    let max_active: usize = std::fs::read_to_string(dir.join("max"))?
        .trim()
        .parse()
        .unwrap_or(0);
    assert!(
        (1..=2).contains(&max_active),
        "proof child concurrency exceeded bound: {max_active}"
    );
    std::fs::remove_file(dir.join("slow"))?;
    Ok(())
}
