//! Live PostgreSQL 18 integration tests for Wave 1 Projects SOTA:
//! unified RBAC (owner, user grant, org_unit Group Project, tenant workspace, outsider 404),
//! project knowledge (files, text snippets, linked KBs, download, capacity),
//! chat moves + incognito guard + ON DELETE SET NULL, and `useAccountMemory`.

use std::error::Error;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use base64::Engine as _;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

fn test_urls() -> Option<(String, String)> {
    let migrator = std::env::var("MIGRATOR_DATABASE_URL").ok()?;
    let app = std::env::var("DATABASE_URL").ok()?;
    Some((migrator, app))
}

fn req(method: Method, uri: &str, token: &str) -> Result<Request<Body>, Box<dyn Error>> {
    Ok(Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())?)
}

fn req_json(
    method: Method,
    uri: &str,
    token: &str,
    body: Value,
) -> Result<Request<Body>, Box<dyn Error>> {
    Ok(Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))?)
}

async fn body_json<T: for<'de> Deserialize<'de>>(res: Response) -> Result<T, Box<dyn Error>> {
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok(serde_json::from_slice(&bytes)?)
}

async fn body_text(res: Response) -> Result<String, Box<dyn Error>> {
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok(String::from_utf8(bytes.to_vec())?)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectDetail {
    id: Uuid,
    name: String,
    can_view: bool,
    can_edit: bool,
    can_manage_access: bool,
    use_account_memory: bool,
    visibility: String,
    org_unit_id: Option<Uuid>,
    org_unit_name: Option<String>,
    file_count: i64,
    kb_count: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileDto {
    id: Uuid,
    filename: String,
    source_kind: String,
    token_estimate: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FilesPage {
    data: Vec<FileDto>,
    capacity_percent: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatDto {
    id: Uuid,
    project_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatDetail {
    session: ChatDto,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatPage {
    data: Vec<ChatDto>,
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "end-to-end PG18 contract scenario covering RBAC, knowledge, group projects, and chat moves"
)]
async fn projects_sota_rbac_knowledge_group_and_chat_moves() -> Result<(), Box<dyn Error>> {
    let Some((migrator_url, app_url)) = test_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };

    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 4).await?;

    let tenant_a = TenantId::new();
    let tenant_b = TenantId::new();
    let owner = UserId::new();
    let teammate = UserId::new();
    let group_member = UserId::new();
    let outsider = UserId::new();

    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'PA'), ($3, $4, 'PB')")
        .bind(tenant_a.as_uuid())
        .bind(format!("proj-a-{tenant_a}"))
        .bind(tenant_b.as_uuid())
        .bind(format!("proj-b-{tenant_b}"))
        .execute(pool.raw_pool())
        .await?;

    let teammate_email = format!("teammate-{teammate}@example.test");
    sqlx::query(
        "INSERT INTO users (id, email, display_name) VALUES \
         ($1, $2, 'Owner'), ($3, $4, 'Teammate'), ($5, $6, 'Group Member'), ($7, $8, 'Outsider')",
    )
    .bind(owner.as_uuid())
    .bind(format!("owner-{owner}@example.test"))
    .bind(teammate.as_uuid())
    .bind(&teammate_email)
    .bind(group_member.as_uuid())
    .bind(format!("grp-{group_member}@example.test"))
    .bind(outsider.as_uuid())
    .bind(format!("out-{outsider}@example.test"))
    .execute(pool.raw_pool())
    .await?;

    for (tenant, user, role) in [
        (tenant_a, owner, "tenant_admin"),
        (tenant_a, teammate, "member"),
        (tenant_a, group_member, "member"),
        (tenant_b, outsider, "member"),
    ] {
        let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) VALUES ($1, $2, $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .bind(role)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Create an org unit "Engineering" and add `group_member` to it.
    let org_unit_id = Uuid::now_v7();
    {
        let mut tx = pool.begin_tenant(tenant_a, Some(owner)).await?;
        sqlx::query("INSERT INTO org_units (id, tenant_id, name) VALUES ($1, $2, 'Engineering')")
            .bind(org_unit_id)
            .bind(tenant_a.as_uuid())
            .execute(tx.conn())
            .await?;
        sqlx::query(
            "INSERT INTO org_unit_closure (tenant_id, ancestor_id, descendant_id, depth) VALUES ($1, $2, $2, 0)",
        )
        .bind(tenant_a.as_uuid())
        .bind(org_unit_id)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO org_unit_members (tenant_id, org_unit_id, user_id) VALUES ($1, $2, $3)",
        )
        .bind(tenant_a.as_uuid())
        .bind(org_unit_id)
        .bind(group_member.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let tok_owner =
        SessionService::issue_bearer_session(&pool, tenant_a, owner, ClientKind::Mobile, "t")
            .await?
            .access_token;
    let tok_mate =
        SessionService::issue_bearer_session(&pool, tenant_a, teammate, ClientKind::Mobile, "t")
            .await?
            .access_token;
    let tok_group = SessionService::issue_bearer_session(
        &pool,
        tenant_a,
        group_member,
        ClientKind::Mobile,
        "t",
    )
    .await?
    .access_token;
    let tok_out =
        SessionService::issue_bearer_session(&pool, tenant_b, outsider, ClientKind::Mobile, "t")
            .await?
            .access_token;

    let (router, _) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        ..AppState::default()
    });

    // 1. Owner creates a private project.
    let res = router
        .clone()
        .oneshot(req_json(
            Method::POST,
            "/v1/projects",
            &tok_owner,
            json!({
                "name": "GTM Launch",
                "description": "Indonesia rollout",
                "instructions": "Always cite project docs."
            }),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let created: Value = body_json(res).await?;
    let project_id = Uuid::parse_str(
        created
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;

    // Owner detail has full capabilities and visibility=private.
    let res = router
        .clone()
        .oneshot(req(
            Method::GET,
            &format!("/v1/projects/{project_id}"),
            &tok_owner,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let detail: ProjectDetail = body_json(res).await?;
    assert_eq!(detail.id, project_id);
    assert_eq!(detail.name, "GTM Launch");
    assert_eq!(detail.kb_count, 0);
    assert!(detail.can_view && detail.can_edit && detail.can_manage_access);
    assert_eq!(detail.visibility, "private");
    assert!(!detail.use_account_memory);

    // Uninvited teammate and cross-tenant outsider get 404.
    for tok in [&tok_mate, &tok_out] {
        let res = router
            .clone()
            .oneshot(req(
                Method::GET,
                &format!("/v1/projects/{project_id}"),
                tok,
            )?)
            .await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    // 2. Owner adds text snippet + uploads a markdown file.
    let res = router
        .clone()
        .oneshot(req_json(
            Method::POST,
            &format!("/v1/projects/{project_id}/texts"),
            &tok_owner,
            json!({ "title": "Pricing Notes", "content": "Enterprise tier is $49 per seat." }),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let text_file: FileDto = body_json(res).await?;
    assert_eq!(text_file.source_kind, "text");
    assert!(text_file.token_estimate > 0);

    let b64 = base64::engine::general_purpose::STANDARD.encode(b"# Spec\nCodeword: ORION-42\n");
    let res = router
        .clone()
        .oneshot(req_json(
            Method::POST,
            &format!("/v1/projects/{project_id}/files"),
            &tok_owner,
            json!({ "filename": "spec.md", "dataBase64": b64 }),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let uploaded: FileDto = body_json(res).await?;
    assert_eq!(uploaded.filename, "spec.md");

    let res = router
        .clone()
        .oneshot(req(
            Method::GET,
            &format!("/v1/projects/{project_id}/files"),
            &tok_owner,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let files_page: FilesPage = body_json(res).await?;
    assert_eq!(files_page.data.len(), 2);
    assert!(files_page.capacity_percent >= 0);

    let res = router
        .clone()
        .oneshot(req(
            Method::GET,
            &format!("/v1/projects/{project_id}/files/{}/content", uploaded.id),
            &tok_owner,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(body_text(res).await?.contains("ORION-42"));

    // 3. Share with teammate as View -> can read, gets 403 on edit/upload.
    let res = router
        .clone()
        .oneshot(req_json(
            Method::POST,
            &format!("/v1/projects/{project_id}/grants"),
            &tok_owner,
            json!({ "principalKind": "user", "email": teammate_email, "accessLevel": "view" }),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);

    let res = router
        .clone()
        .oneshot(req(
            Method::GET,
            &format!("/v1/projects/{project_id}"),
            &tok_mate,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let mate_detail: ProjectDetail = body_json(res).await?;
    assert!(mate_detail.can_view && !mate_detail.can_edit && !mate_detail.can_manage_access);
    assert_eq!(mate_detail.visibility, "shared");
    assert_eq!(mate_detail.file_count, 2);

    let res = router
        .clone()
        .oneshot(req_json(
            Method::PATCH,
            &format!("/v1/projects/{project_id}"),
            &tok_mate,
            json!({ "instructions": "Hacked" }),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Promote teammate to Edit -> can toggle useAccountMemory, still 403 on grants.
    let res = router
        .clone()
        .oneshot(req_json(
            Method::POST,
            &format!("/v1/projects/{project_id}/grants"),
            &tok_owner,
            json!({ "principalKind": "user", "principalId": teammate.as_uuid(), "accessLevel": "edit" }),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);

    let res = router
        .clone()
        .oneshot(req_json(
            Method::PATCH,
            &format!("/v1/projects/{project_id}"),
            &tok_mate,
            json!({ "useAccountMemory": true }),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);

    let res = router
        .clone()
        .oneshot(req_json(
            Method::POST,
            &format!("/v1/projects/{project_id}/grants"),
            &tok_mate,
            json!({ "principalKind": "tenant", "accessLevel": "view" }),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // 4. Group Project via `orgUnitId`: group_member automatically has Edit access!
    let res = router
        .clone()
        .oneshot(req_json(
            Method::POST,
            "/v1/projects",
            &tok_owner,
            json!({
                "name": "Eng Platform",
                "orgUnitId": org_unit_id
            }),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let grp_created: Value = body_json(res).await?;
    let grp_proj_id = Uuid::parse_str(
        grp_created
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;

    let res = router
        .clone()
        .oneshot(req(
            Method::GET,
            &format!("/v1/projects/{grp_proj_id}"),
            &tok_group,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let grp_detail: ProjectDetail = body_json(res).await?;
    assert!(grp_detail.can_view && grp_detail.can_edit);
    assert_eq!(grp_detail.org_unit_id, Some(org_unit_id));
    assert_eq!(grp_detail.org_unit_name.as_deref(), Some("Engineering"));

    // 5. Chat move in/out + ?q= search + incognito rejection + ON DELETE SET NULL!
    let res = router
        .clone()
        .oneshot(req_json(
            Method::POST,
            "/v1/chats",
            &tok_owner,
            json!({ "title": "Incognito bad", "isIncognito": true, "projectId": project_id }),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let res = router
        .clone()
        .oneshot(req_json(
            Method::POST,
            "/v1/chats",
            &tok_owner,
            json!({ "title": "Rollout checklist" }),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let chat: ChatDto = body_json(res).await?;
    assert_eq!(chat.project_id, None);

    // Move chat into project.
    let res = router
        .clone()
        .oneshot(req_json(
            Method::PUT,
            &format!("/v1/chats/{}/project", chat.id),
            &tok_owner,
            json!({ "projectId": project_id }),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let moved: ChatDto = body_json(res).await?;
    assert_eq!(moved.project_id, Some(project_id));

    // Search chats inside project via ?projectId=...&q=checklist.
    let res = router
        .clone()
        .oneshot(req(
            Method::GET,
            &format!("/v1/chats?projectId={project_id}&q=checklist"),
            &tok_owner,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let page: ChatPage = body_json(res).await?;
    assert_eq!(page.data.len(), 1);
    assert_eq!(page.data.first().map(|c| c.id), Some(chat.id));

    // Delete project -> chat survives with projectId=null (ON DELETE SET NULL).
    let res = router
        .clone()
        .oneshot(req(
            Method::DELETE,
            &format!("/v1/projects/{project_id}"),
            &tok_owner,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);

    let res = router
        .clone()
        .oneshot(req(
            Method::GET,
            &format!("/v1/chats/{}", chat.id),
            &tok_owner,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let surviving: ChatDetail = body_json(res).await?;
    assert_eq!(surviving.session.project_id, None);

    Ok(())
}
