//! A turn takes at most 24 tools. The ones an agent has switched off must not use up those places.
use super::*;

#[tokio::test]
async fn the_tools_kept_on_a_large_server_are_the_ones_offered() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, mock) = spawn_mcp().await?;
    mock.extra_tools.store(30, Ordering::SeqCst);
    let (server, _) = f.create_server(&base, "tenant_service").await?;
    let synced = f.sync(server).await?;
    let agent = f
        .expect(
            Method::POST,
            "/v1/agents",
            &f.admin,
            Some(json!({ "name": "Many", "systemPrompt": "x", "status": "published" })),
            StatusCode::OK,
        )
        .await?;
    let agent = id(&agent)?;
    let offered_with = async |overrides: Value| -> TestResult<Vec<String>> {
        f.expect(
            Method::PUT,
            &format!("/v1/agents/{agent}/mcp-profiles/{server}"),
            &f.admin,
            Some(json!({ "isEnabled": true, "toolOverrides": overrides })),
            StatusCode::OK,
        )
        .await?;
        let chat = f.create_chat(&f.admin, Some(agent)).await?;
        f.expect_sse(&f.admin, &chat.to_string(), json!({ "content": "hello" }))
            .await?;
        let mut names = tool_names(&f.last_llm_request()?);
        names.retain(|name| name.starts_with("aa_") || name.contains("notion"));
        Ok(names)
    };

    let all = offered_with(json!({})).await?;
    assert_eq!(all.len(), 24, "the limit is reached: {all:?}");
    assert!(!all.iter().any(|name| name.contains("notion")), "{all:?}");

    let mut off = serde_json::Map::new();
    for n in 0..30 {
        let tool = tool_id(&synced, &format!("aa_{n:02}"))?;
        off.insert(tool.to_string(), json!({ "enabled": false }));
    }
    let kept = offered_with(Value::Object(off)).await?;
    assert_eq!(kept, ["notion_search"]);
    Ok(())
}
