//! Live PostgreSQL 18 tests for Phase 4 editor, grounding, and tool configuration routes.

#[path = "phase4/fixture.rs"]
mod fixture;
#[path = "phase4/model_prompt.rs"]
mod model_prompt;

use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use axum::http::{Method, StatusCode};
use fixture::{Fixture, TestResult, at, id};
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test]
async fn agent_and_project_editor_enforce_resource_grants() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let agent = f
        .create(
            "/v1/agents",
            json!({"name":"Phase 4", "status":"draft"}),
            StatusCode::OK,
        )
        .await?;
    let agent_id = id(&agent)?;
    let agent_path = format!("/v1/agents/{agent_id}");
    let kb_id = Uuid::now_v7();
    let tool_id = Uuid::now_v7();
    let fields = json!({
        "name":"Published", "description":"editor", "systemPrompt":"Answer from policy.",
        "intendedPurpose":"Assistance", "riskTier":"medium",
        "modelId":"phase4-model", "openingQuestions":["What changed?"], "citeSources":false,
        "onlyFromSources":true, "memoryEnabled":false, "answerLength":"thorough",
        "refusedTopics":"Payroll", "kbIds":[kb_id], "toolIds":[tool_id], "publish":true
    });
    for token in [&f.peer, &f.outsider] {
        f.request(
            Method::PATCH,
            &agent_path,
            token,
            Some(fields.clone()),
            StatusCode::NOT_FOUND,
        )
        .await?;
        f.request(
            Method::DELETE,
            &agent_path,
            token,
            None,
            StatusCode::NOT_FOUND,
        )
        .await?;
    }
    let updated = f
        .json(
            Method::PATCH,
            &agent_path,
            &f.owner,
            Some(fields.clone()),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&updated, "/version")?, &json!(2));
    assert_eq!(at(&updated, "/status")?, &json!("published"));
    for (key, expected) in fields.as_object().ok_or("expected editor fields")? {
        if key != "publish" {
            assert_eq!(updated.get(key), Some(expected), "{key}");
        }
    }
    let loaded = f
        .json(Method::GET, &agent_path, &f.owner, None, StatusCode::OK)
        .await?;
    assert_eq!(loaded, updated);
    f.request(
        Method::DELETE,
        &agent_path,
        &f.owner,
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    f.request(
        Method::GET,
        &agent_path,
        &f.owner,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;

    let project = f
        .create("/v1/projects", json!({"name":"Old"}), StatusCode::CREATED)
        .await?;
    let project_id = id(&project)?;
    let project_path = format!("/v1/projects/{project_id}");
    let patch =
        json!({"name":"New","description":"Description","instructions":"Always use metric units."});
    for token in [&f.peer, &f.outsider] {
        f.request(
            Method::PATCH,
            &project_path,
            token,
            Some(patch.clone()),
            StatusCode::NOT_FOUND,
        )
        .await?;
    }
    let updated = f
        .json(
            Method::PATCH,
            &project_path,
            &f.owner,
            Some(patch),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&updated, "/name")?, "New");
    assert_eq!(at(&updated, "/description")?, "Description");
    assert_eq!(at(&updated, "/instructions")?, "Always use metric units.");
    let listed = f
        .json(Method::GET, "/v1/projects", &f.owner, None, StatusCode::OK)
        .await?;
    assert_eq!(at(&listed, "/data/0")?, &updated);
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.actor)).await?;
    RbacStore::upsert_resource_grant(
        &mut tx,
        "project",
        project_id,
        PrincipalKind::User,
        f.peer_id.as_uuid(),
        AccessLevel::Edit,
    )
    .await?;
    tx.commit().await?;
    let delegated = f
        .json(
            Method::PATCH,
            &project_path,
            &f.peer,
            Some(json!({"description":"Delegated edit"})),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&delegated, "/description")?, "Delegated edit");
    Ok(())
}

#[tokio::test]
async fn prism_versions_persist_initial_and_patched_content() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let base = "<main><h1 data-rid=\"title\">old</h1></main>";
    let prism = f.create("/v1/prisms", json!({
        "kind":"html", "title":"Phase 4 Prism", "bodyContent":base, "entryFile":"index.html",
        "files":[{"path":"index.html","contentType":"text/html","sizeBytes":base.len(),
                  "sha256Hex":agents_mcp::sha256_hex(base)}]
    }), StatusCode::OK).await?;
    let path = format!("/v1/prisms/{}", id(&prism)?);
    let version = f
        .create(
            &format!("{path}/versions"),
            json!({
                "baseHtml":base, "patch":[{"rid":"title","replaceInnerHtml":"<em>new</em>"}]
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&version, "/bodyContent")?,
        "<main><h1 data-rid=\"title\"><em>new</em></h1></main>"
    );
    let loaded = f
        .json(Method::GET, &path, &f.owner, None, StatusCode::OK)
        .await?;
    assert_eq!(at(&loaded, "/versions/0")?, &version);
    assert_eq!(at(&loaded, "/versions/1/bodyContent")?, base);
    f.request(
        Method::DELETE,
        &path,
        &f.outsider,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    f.request(
        Method::DELETE,
        &path,
        &f.owner,
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    f.request(Method::GET, &path, &f.owner, None, StatusCode::NOT_FOUND)
        .await?;
    Ok(())
}

#[tokio::test]
async fn knowledge_search_and_chat_citations_are_granted_and_incognito_safe() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let kb = f
        .create(
            "/v1/kb",
            json!({"name":"Travel","description":"Policies"}),
            StatusCode::CREATED,
        )
        .await?;
    let kb_id = id(&kb)?;
    let kb_path = format!("/v1/kb/{kb_id}");
    let documents_path = format!("{kb_path}/documents");
    let document = f.create(&documents_path, json!({
        "title":"Rail policy", "sourceType":"markdown", "filename":"travel.md",
        "contentText":"Staff can request reimbursement for rail travel.\nKeep all receipts.", "pageCount":2
    }), StatusCode::CREATED).await?;
    let doc_id = id(&document)?;
    let doc_path = format!("{documents_path}/{doc_id}");
    let query = json!({"query":"reimbursement","kbIds":[kb_id]});
    for token in [&f.outsider, &f.peer] {
        let search = f
            .json(
                Method::POST,
                "/v1/kb/search",
                token,
                Some(query.clone()),
                StatusCode::OK,
            )
            .await?;
        assert_eq!(at(&search, "/hits")?, &json!([]));
        f.request(
            Method::GET,
            &documents_path,
            token,
            None,
            StatusCode::NOT_FOUND,
        )
        .await?;
    }
    let listed = f
        .json(Method::GET, &documents_path, &f.owner, None, StatusCode::OK)
        .await?;
    assert_eq!(at(&listed, "/data/0")?, &document);
    let bases = f
        .json(
            Method::GET,
            "/v1/kb?limit=1",
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&bases, "/data/0/documentCount")?, 1);
    let search = f
        .create("/v1/kb/search", query.clone(), StatusCode::OK)
        .await?;
    assert_eq!(at(&search, "/hits/0/docId")?, &json!(doc_id));
    let snippet = at(&search, "/hits/0/snippet")?
        .as_str()
        .ok_or("expected snippet")?;
    assert!(snippet.contains("reimbursement") && !snippet.contains('\n'));
    let substring = f
        .create("/v1/kb/search", json!({"query":"imburse"}), StatusCode::OK)
        .await?;
    assert_eq!(at(&substring, "/hits/0/docId")?, &json!(doc_id));

    let agent = f
        .create(
            "/v1/agents",
            json!({"name":"Travel Agent","kbIds":[kb_id]}),
            StatusCode::OK,
        )
        .await?;
    let agent_id = id(&agent)?;
    f.request(
        Method::POST,
        "/v1/chats",
        &f.outsider,
        Some(json!({"agentId":agent_id})),
        StatusCode::NOT_FOUND,
    )
    .await?;
    for incognito in [false, true] {
        let chat = f
            .create(
                "/v1/chats",
                json!({"agentId":agent_id,"isIncognito":incognito}),
                StatusCode::CREATED,
            )
            .await?;
        let chat_id = id(&chat)?;
        assert_eq!(at(&chat, "/agentId")?, &json!(agent_id));
        let path = format!("/v1/chats/{chat_id}");
        let mut message = json!({"content":"reimbursement"});
        if incognito {
            message = json!({"content":"reimbursement","kbIds":[kb_id]});
        }
        let stream = f
            .request(
                Method::POST,
                &format!("{path}/messages"),
                &f.owner,
                Some(message),
                StatusCode::OK,
            )
            .await?;
        assert_eq!(stream.contains("event: citations"), !incognito, "{stream}");
        assert_eq!(
            stream.contains("Echo: reimbursement [1]"),
            !incognito,
            "{stream}"
        );
        if !incognito {
            assert!(stream.find("event: citations") < stream.find("event: done"));
        }
        let loaded = f
            .json(Method::GET, &path, &f.owner, None, StatusCode::OK)
            .await?;
        assert_eq!(at(&loaded, "/messages/0/citations")?, &json!([]));
        let mut tx = f.pool.begin_tenant(f.tenant, Some(f.actor)).await?;
        let persisted: Value = sqlx::query_scalar(
            "SELECT citations FROM chat_messages WHERE session_id = $1 AND role = 'assistant'",
        )
        .bind(chat_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(at(&loaded, "/messages/1/citations")?, &persisted);
        if incognito {
            assert_eq!(persisted, json!([]));
        } else {
            assert_eq!(at(&persisted, "/0/docId")?, &json!(doc_id));
        }
    }
    // Default chat modes: `knowledge-chat` automatically searches all accessible KBs without
    // passing kbIds/agentId, while `just-chat` skips KB retrieval. Incognito still blocks both.
    for (mode, incognito, expect_cites) in [
        ("just-chat", false, false),
        ("knowledge-chat", false, true),
        ("knowledge-chat", true, false),
    ] {
        let mode_chat = f
            .create(
                "/v1/chats",
                json!({"isIncognito": incognito}),
                StatusCode::CREATED,
            )
            .await?;
        let mode_chat_id = id(&mode_chat)?;
        let mode_stream = f
            .request(
                Method::POST,
                &format!("/v1/chats/{mode_chat_id}/messages"),
                &f.owner,
                Some(json!({"content": "reimbursement", "model": mode})),
                StatusCode::OK,
            )
            .await?;
        assert_eq!(
            mode_stream.contains("event: citations"),
            expect_cites,
            "mode={mode} incognito={incognito} stream={mode_stream}"
        );
    }
    f.request(
        Method::DELETE,
        &doc_path,
        &f.peer,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    f.request(
        Method::DELETE,
        &doc_path,
        &f.owner,
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    f.request(
        Method::DELETE,
        &kb_path,
        &f.owner,
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    f.request(
        Method::GET,
        &documents_path,
        &f.owner,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn mcp_configuration_pins_schemas_and_limits_approval_visibility() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let schema = json!({"type":"object","properties":{"input":{"type":"string"}}});
    let hash = agents_mcp::compute_schema_hash(&schema);
    let server = f.create("/v1/mcp/servers", json!({
        "name":"Tools", "endpointUrl":"https://tools.example.test/mcp", "credentialMode":"personal",
        "tools":[{"toolName":"echo","description":"Echo text","inputSchema":schema,"pinnedParams":{"x":"fixed"}}]
    }), StatusCode::CREATED).await?;
    let server_id = id(&server)?;
    let tool_id = id(at(&server, "/tools/0")?)?;
    assert_eq!(at(&server, "/tools/0/schemaSha256")?, &hash);
    let listed = f
        .json(
            Method::GET,
            "/v1/mcp/servers",
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&listed, "/data/0")?, &server);
    let path = format!("/v1/mcp/servers/{server_id}");
    let patch = json!({"name":"Renamed","isEnabled":false,"toolUpdates":[{"toolId":tool_id,"isDelegatedEnabled":true}]});
    f.request(
        Method::PATCH,
        &path,
        &f.outsider,
        Some(patch.clone()),
        StatusCode::NOT_FOUND,
    )
    .await?;
    let updated = f
        .json(Method::PATCH, &path, &f.owner, Some(patch), StatusCode::OK)
        .await?;
    assert_eq!(at(&updated, "/name")?, "Renamed");
    assert_eq!(at(&updated, "/isEnabled")?, false);
    assert_eq!(at(&updated, "/tools/0/isDelegatedEnabled")?, true);
    let approval = f.create("/v1/mcp/approvals", json!({
        "serverId":server_id,"toolName":"echo","resourceVersion":1,"toolSchemaSha256":hash,"args":{}
    }), StatusCode::CREATED).await?;
    let listed = f
        .json(
            Method::GET,
            "/v1/mcp/approvals",
            &f.owner,
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&listed, "/data/0/approvalId")?,
        at(&approval, "/approvalId")?
    );
    for token in [&f.peer, &f.outsider] {
        let listed = f
            .json(
                Method::GET,
                "/v1/mcp/approvals",
                token,
                None,
                StatusCode::OK,
            )
            .await?;
        assert_eq!(at(&listed, "/data")?, &json!([]));
    }
    f.request(
        Method::DELETE,
        &path,
        &f.owner,
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    f.request(Method::DELETE, &path, &f.owner, None, StatusCode::NOT_FOUND)
        .await?;
    Ok(())
}

#[tokio::test]
async fn pipelines_gate_each_step_and_deck_validation_returns_layout_errors() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let pipeline = f
        .create(
            "/v1/pipelines",
            json!({
                "name":"Approval pipeline","steps":[
                    {"name":"Start","toolName":"echo"},
                    {"name":"First approval","toolName":"echo","requiresApproval":true},
                    {"name":"Second approval","toolName":"echo","requiresApproval":true}
                ]
            }),
            StatusCode::CREATED,
        )
        .await?;
    let path = format!("/v1/pipelines/{}", id(&pipeline)?);
    let run_path = format!("{path}/run");
    f.request(
        Method::POST,
        &run_path,
        &f.outsider,
        Some(json!({})),
        StatusCode::NOT_FOUND,
    )
    .await?;
    let paused = f
        .create(
            &run_path,
            json!({"approvedStepIndices":[1]}),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&paused, "/status")?, "awaiting_approval");
    assert_eq!(at(&paused, "/stepStates/1/status")?, "succeeded");
    assert_eq!(at(&paused, "/stepStates/2/status")?, "awaiting_approval");

    let finished = f
        .create(
            &run_path,
            json!({"approvedStepIndices":[1,2]}),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&finished, "/status")?, "succeeded");
    assert_eq!(at(&finished, "/stepStates/2/output")?, "Start");
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.actor)).await?;
    let persisted: Value =
        sqlx::query_scalar("SELECT step_states_json FROM pipeline_runs WHERE id = $1")
            .bind(id(&finished)?)
            .fetch_one(tx.conn())
            .await?;
    tx.commit().await?;
    assert_eq!(at(&finished, "/stepStates")?, &persisted);
    f.request(
        Method::DELETE,
        &path,
        &f.owner,
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    f.request(
        Method::POST,
        &run_path,
        &f.owner,
        Some(json!({})),
        StatusCode::NOT_FOUND,
    )
    .await?;

    let validated = f.create("/v1/sandbox/validate-deck", json!({
        "deck":{"title":"Phase 4","themeId":"default","aspectRatio":"16:9",
                "slides":[{"slideNumber":1,"layoutKind":"title","heading":"Title","bullets":[]}]},
        "layoutReport":{"fontsReady":false,"consoleErrors":[],"uncaughtExceptions":[],
                        "horizontalOverflowPx":0,"clippedElements":[]}
    }), StatusCode::OK).await?;
    assert_eq!(at(&validated, "/valid")?, true);
    assert_eq!(at(&validated, "/layoutOk")?, false);
    assert_eq!(at(&validated, "/layoutViolations/0")?, "fonts_not_ready");
    Ok(())
}
