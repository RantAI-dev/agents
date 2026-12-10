//! Verify that a live model adapter receives the workspace and agent context.

use std::sync::Arc;

use agents_server::{AppState, build_router_and_openapi};
use axum::http::{Method, StatusCode};
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{Duration, timeout};

use super::fixture::{Fixture, TestResult, at, id};

/// The provider also receives the turn's decision question (`response_format` is set on it); these
/// assertions are about the chat request, which is the one without a schema.
async fn next_chat_request(captured: &mut mpsc::UnboundedReceiver<Value>) -> TestResult<Value> {
    loop {
        let request = timeout(Duration::from_secs(2), captured.recv())
            .await?
            .ok_or("provider disconnected")?;
        if request.get("response_format").is_none() {
            return Ok(request);
        }
    }
}

#[tokio::test]
async fn model_receives_agent_project_and_grounding_prompt() -> TestResult {
    let Some(mut f) = Fixture::new().await? else {
        return Ok(());
    };
    let (requests, mut captured) = mpsc::unbounded_channel();
    let provider = Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |Json(request): Json<Value>| async move {
            let _ = requests.send(request);
            (
                [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                "data: {\"choices\":[{\"delta\":{\"content\":\"Grounded reply [1]\"}}]}\n\ndata: [DONE]\n\n",
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/v1", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, provider).await });
    (f.app, _) = build_router_and_openapi(AppState {
        db: Some(f.pool.clone()),
        llm_base_url: Some(Arc::from(base)),
        ..AppState::default()
    });

    let kb = f
        .create("/v1/kb", json!({"name":"Travel"}), StatusCode::CREATED)
        .await?;
    let kb_id = id(&kb)?;
    f.create(
        &format!("/v1/kb/{kb_id}/documents"),
        json!({"title":"Rail policy","contentText":"Rail tickets are reimbursed."}),
        StatusCode::CREATED,
    )
    .await?;
    let agent = f
        .create(
            "/v1/agents",
            json!({
                "name":"Travel Guide", "kbIds":[kb_id], "modelId":"travel-agent-model",
                "systemPrompt":"You are the travel guide.", "answerLength":"short",
                "refusedTopics":"Payroll", "onlyFromSources":true
            }),
            StatusCode::OK,
        )
        .await?;
    let project = f
        .create(
            "/v1/projects",
            json!({
                "name":"Travel Project", "instructions":"Use company policy wording."
            }),
            StatusCode::CREATED,
        )
        .await?;
    let chat = f
        .create(
            "/v1/chats",
            json!({
                "agentId":id(&agent)?, "projectId":id(&project)?
            }),
            StatusCode::CREATED,
        )
        .await?;
    let path = format!("/v1/chats/{}/messages", id(&chat)?);
    for (requested, resolved) in [
        (None, "travel-agent-model"),
        (Some("auto"), "travel-agent-model"),
        (Some("override-model"), "override-model"),
    ] {
        let sse = f
            .request(
                Method::POST,
                &path,
                &f.owner,
                Some(json!({"content":"rail","model":requested})),
                StatusCode::OK,
            )
            .await?;
        assert!(sse.contains("Grounded reply [1]") && sse.contains("event: citations"));
        let request = next_chat_request(&mut captured).await?;
        assert_eq!(at(&request, "/model")?, resolved);
        assert_eq!(at(&request, "/messages/0/role")?, "system");
        let prompt = at(&request, "/messages/0/content")?
            .as_str()
            .ok_or("expected system prompt")?;
        for expected in [
            "You are the travel guide.",
            "Use company policy wording.",
            "Answer length: short.",
            "Do not answer questions about: Payroll.",
            "Answer only from the supplied sources.",
            "[1] Rail policy (p.1): Rail tickets are reimbursed.",
        ] {
            assert!(
                prompt.contains(expected),
                "missing {expected:?} in {prompt:?}"
            );
        }
        assert_eq!(at(&request, "/messages/1/content")?, "rail");
    }
    server.abort();
    Ok(())
}
