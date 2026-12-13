//! What has not been published belongs to the agent's editors.
use super::*;

/// The agent as `who` finds it in the list, if it is there.
async fn listed(f: &Fixture, who: &Member, agent: Uuid) -> TestResult<Option<Value>> {
    let page = f
        .call(who, Method::GET, "/v1/agents", None, StatusCode::OK)
        .await?;
    Ok(arr(&page, "data")?
        .iter()
        .find(|row| row.get("id").and_then(Value::as_str) == Some(&agent.to_string()))
        .cloned())
}

async fn people(f: &Fixture, agent: Uuid) -> TestResult<(Member, Member)> {
    let viewer = f.member("viewer", &["agent.view"]).await?;
    let editor = f.member("editor", &["agent.view", "agent.edit"]).await?;
    f.grant_agent(agent, &viewer, AccessLevel::View).await?;
    f.grant_agent(agent, &editor, AccessLevel::Edit).await?;
    Ok((viewer, editor))
}

#[tokio::test]
async fn a_viewer_reads_the_live_version_while_editors_read_the_draft() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let agent = f
        .agent(json!({
            "name": "LIVE_NAME", "description": "LIVE_ABOUT", "systemPrompt": "LIVE_PROMPT",
            "openingQuestions": ["LIVE_QUESTION"], "refusedTopics": "LIVE_TOPICS",
            "answerLength": "short", "status": "published"
        }))
        .await?;
    let (viewer, editor) = people(&f, agent).await?;
    let path = format!("/v1/agents/{agent}");
    let before = f
        .call(&viewer, Method::GET, &path, None, StatusCode::OK)
        .await?;
    f.call(
        &f.owner,
        Method::PATCH,
        &path,
        Some(json!({
            "name": "DRAFT_NAME", "description": "DRAFT_ABOUT", "systemPrompt": "DRAFT_PROMPT",
            "openingQuestions": ["DRAFT_QUESTION"], "refusedTopics": "DRAFT_TOPICS",
            "answerLength": "thorough", "kbIds": [Uuid::now_v7()]
        })),
        StatusCode::OK,
    )
    .await?;

    for who in [&f.owner, &editor] {
        let one = f
            .call(who, Method::GET, &path, None, StatusCode::OK)
            .await?;
        let row = listed(&f, who, agent)
            .await?
            .ok_or("missing for an editor")?;
        for seen in [one, row] {
            assert_eq!(at(&seen, "/systemPrompt")?, "DRAFT_PROMPT");
            assert_eq!(at(&seen, "/hasUnpublishedChanges")?, true);
        }
    }
    let one = f
        .call(&viewer, Method::GET, &path, None, StatusCode::OK)
        .await?;
    let row = listed(&f, &viewer, agent)
        .await?
        .ok_or("missing for a viewer")?;
    for seen in [one, row] {
        assert!(!seen.to_string().contains("DRAFT_"), "{seen}");
        assert_eq!(seen, before);
    }
    Ok(())
}

#[tokio::test]
async fn an_agent_never_published_exists_only_for_its_editors() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let agent = f
        .agent(json!({"name": "Desk", "systemPrompt": "DRAFT_PROMPT", "status": "draft"}))
        .await?;
    let (viewer, editor) = people(&f, agent).await?;
    let reads = [
        "",
        "/versions",
        "/evals",
        "/mcp-profiles",
        "/analytics",
        "/grants",
    ]
    .map(|tail| format!("/v1/agents/{agent}{tail}"));
    assert!(listed(&f, &viewer, agent).await?.is_none());
    let page = f
        .call(
            &viewer,
            Method::GET,
            "/v1/agents?limit=1",
            None,
            StatusCode::OK,
        )
        .await?;
    assert!(!page.to_string().contains(&agent.to_string()), "{page}");
    // Someone whose role cannot edit still reads the draft they made themselves.
    let own = f
        .call(
            &viewer,
            Method::POST,
            "/v1/agents",
            Some(json!({"name": "Mine", "systemPrompt": "MY_DRAFT", "status": "draft"})),
            StatusCode::OK,
        )
        .await?;
    let own = id(&own)?;
    assert!(listed(&f, &viewer, own).await?.is_some());
    f.call(
        &viewer,
        Method::GET,
        &format!("/v1/agents/{own}"),
        None,
        StatusCode::OK,
    )
    .await?;
    assert!(listed(&f, &editor, agent).await?.is_some());
    for path in &reads {
        f.call(&viewer, Method::GET, path, None, StatusCode::NOT_FOUND)
            .await?;
        f.call(&editor, Method::GET, path, None, StatusCode::OK)
            .await?;
    }

    f.call(
        &f.owner,
        Method::PATCH,
        &format!("/v1/agents/{agent}"),
        Some(json!({"publish": true})),
        StatusCode::OK,
    )
    .await?;
    assert!(listed(&f, &viewer, agent).await?.is_some());
    for path in &reads {
        f.call(&viewer, Method::GET, path, None, StatusCode::OK)
            .await?;
    }
    Ok(())
}
