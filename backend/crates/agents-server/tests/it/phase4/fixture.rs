use std::error::Error;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

pub(super) type TestResult<T = ()> = Result<T, Box<dyn Error>>;

pub(super) struct Fixture {
    pub(super) app: Router,
    pub(super) pool: DbPool,
    pub(super) tenant: TenantId,
    pub(super) actor: UserId,
    pub(super) owner: String,
    pub(super) peer: String,
    pub(super) peer_id: UserId,
    pub(super) outsider: String,
}

impl Fixture {
    pub(super) async fn new() -> TestResult<Option<Self>> {
        let (Ok(migrator_url), Ok(app_url)) = (
            std::env::var("MIGRATOR_DATABASE_URL"),
            std::env::var("DATABASE_URL"),
        ) else {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
            );
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(&app_url, 4).await?;
        let tenant = TenantId::new();
        let other = TenantId::new();
        let actor = UserId::new();
        let peer = UserId::new();
        let outsider = UserId::new();

        for id in [tenant, other] {
            sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Phase 4')")
                .bind(id.as_uuid())
                .bind(format!("phase4-{id}"))
                .execute(migrator.raw_pool())
                .await?;
        }
        for user in [actor, peer, outsider] {
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Phase 4')")
                .bind(user.as_uuid())
                .bind(format!("phase4-{user}@example.test"))
                .execute(migrator.raw_pool())
                .await?;
        }
        for (tenant_id, users) in [(tenant, vec![actor, peer]), (other, vec![outsider])] {
            let mut tx = pool.begin_tenant(tenant_id, None).await?;
            let role = RbacStore::create_role(&mut tx, "admin", "Phase 4 Admin", &["*".to_owned()])
                .await?;
            for user in users {
                sqlx::query(
                    "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug)
                     VALUES ($1, $2, $3, 'admin')",
                )
                .bind(Uuid::now_v7())
                .bind(tenant_id.as_uuid())
                .bind(user.as_uuid())
                .execute(tx.conn())
                .await?;
                RbacStore::assign_role(&mut tx, user, role, None).await?;
            }
            tx.commit().await?;
        }
        let owner = token(&pool, tenant, actor).await?;
        let peer_id = peer;
        let peer = token(&pool, tenant, peer).await?;
        let outsider = token(&pool, other, outsider).await?;
        let (app, openapi) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            ..AppState::default()
        });
        for (path, method) in [
            ("/v1/agents/{id}", Method::PATCH),
            ("/v1/agents/{id}", Method::DELETE),
            ("/v1/projects/{id}", Method::PATCH),
            ("/v1/prisms/{id}", Method::DELETE),
            ("/v1/kb", Method::GET),
            ("/v1/kb", Method::POST),
            ("/v1/kb/{id}", Method::DELETE),
            ("/v1/kb/{id}/documents", Method::GET),
            ("/v1/kb/{id}/documents", Method::POST),
            ("/v1/kb/{id}/documents/{docId}", Method::DELETE),
            ("/v1/kb/search", Method::POST),
            ("/v1/mcp/servers", Method::GET),
            ("/v1/mcp/servers", Method::POST),
            ("/v1/mcp/servers/{id}", Method::PATCH),
            ("/v1/mcp/servers/{id}", Method::DELETE),
            ("/v1/mcp/approvals", Method::GET),
            ("/v1/pipelines", Method::GET),
            ("/v1/pipelines", Method::POST),
            ("/v1/pipelines/{id}", Method::DELETE),
            ("/v1/pipelines/{id}/run", Method::POST),
            ("/v1/sandbox/validate-deck", Method::POST),
        ] {
            let operation = openapi
                .paths
                .paths
                .get(path)
                .ok_or("OpenAPI path missing")?;
            let documented = match method {
                Method::GET => operation.get.is_some(),
                Method::POST => operation.post.is_some(),
                Method::PATCH => operation.patch.is_some(),
                Method::DELETE => operation.delete.is_some(),
                _ => false,
            };
            assert!(documented, "OpenAPI operation missing: {method} {path}");
        }
        Ok(Some(Self {
            app,
            pool,
            tenant,
            actor,
            owner,
            peer,
            peer_id,
            outsider,
        }))
    }

    pub(super) async fn request(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
        status: StatusCode,
    ) -> TestResult<String> {
        let req = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))?;
        let res = self.app.clone().oneshot(req).await?;
        let actual = res.status();
        let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
        assert_eq!(actual, status, "{method} {path}: {text}");
        Ok(text)
    }

    pub(super) async fn json(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
        status: StatusCode,
    ) -> TestResult<Value> {
        Ok(serde_json::from_str(
            &self.request(method, path, token, body, status).await?,
        )?)
    }

    pub(super) async fn create(
        &self,
        path: &str,
        body: Value,
        status: StatusCode,
    ) -> TestResult<Value> {
        self.json(Method::POST, path, &self.owner, Some(body), status)
            .await
    }
}

async fn token(pool: &DbPool, tenant: TenantId, user: UserId) -> TestResult<String> {
    Ok(
        SessionService::issue_bearer_session(pool, tenant, user, ClientKind::Mobile, "ios")
            .await?
            .access_token,
    )
}

pub(super) fn id(value: &Value) -> TestResult<Uuid> {
    Ok(serde_json::from_value(
        value.get("id").ok_or("missing id")?.clone(),
    )?)
}

pub(super) fn at<'a>(value: &'a Value, path: &str) -> TestResult<&'a Value> {
    value
        .pointer(path)
        .ok_or_else(|| format!("missing {path} in {value}").into())
}
