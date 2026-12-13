//! An agent may have more tools than a model should read at once. The rest are named in the prompt
//! and loaded when the model asks, under the same rules as any other call.
use super::*;

struct Many {
    fixture: Fixture,
    mock: Arc<MockMcp>,
    server: Uuid,
    synced: Value,
    agent: Uuid,
}

impl Many {
    /// An agent on a server with 35 tools, `notion-search` among them and last by name.
    async fn new() -> TestResult<Option<Self>> {
        let Some(fixture) = Fixture::new().await? else {
            return Ok(None);
        };
        let (base, mock) = spawn_mcp().await?;
        mock.extra_tools.store(30, Ordering::SeqCst);
        let (server, _) = fixture.create_server(&base, "tenant_service").await?;
        let synced = fixture.sync(server).await?;
        let agent = fixture
            .expect(
                Method::POST,
                "/v1/agents",
                &fixture.admin,
                Some(json!({ "name": "Many", "systemPrompt": "x", "status": "published" })),
                StatusCode::OK,
            )
            .await?;
        Ok(Some(Self {
            agent: id(&agent)?,
            fixture,
            mock,
            server,
            synced,
        }))
    }

    async fn attach(&self, overrides: Value) -> TestResult {
        self.fixture
            .expect(
                Method::PUT,
                &format!("/v1/agents/{}/mcp-profiles/{}", self.agent, self.server),
                &self.fixture.admin,
                Some(json!({ "isEnabled": true, "toolOverrides": overrides })),
                StatusCode::OK,
            )
            .await?;
        Ok(())
    }

    async fn ask(&self, content: &str) -> TestResult<String> {
        let f = &self.fixture;
        let chat = f.create_chat(&f.admin, Some(self.agent)).await?;
        f.expect_sse(&f.admin, &chat.to_string(), json!({ "content": content }))
            .await
    }

    fn offered(&self) -> TestResult<Vec<String>> {
        let mut names = tool_names(&self.fixture.last_llm_request()?);
        names.retain(|name| {
            name.starts_with("aa_") || name.contains("notion") || name == "find_tools"
        });
        Ok(names)
    }
}

#[tokio::test]
async fn a_long_tool_list_is_named_and_the_tool_asked_for_is_called() -> TestResult {
    let Some(many) = Many::new().await? else {
        return Ok(());
    };
    let search = tool_id(&many.synced, "notion-search")?;
    many.fixture
        .patch_tool(
            many.server,
            search,
            json!({ "approvalPolicy": "automatic", "capabilityClassification": "read_only" }),
        )
        .await?;
    many.attach(json!({})).await?;

    many.ask("hello").await?;
    assert_eq!(many.offered()?, ["find_tools"]);
    let prompt = system_prompt(&many.fixture.last_llm_request()?);
    for name in ["notion_search", "aa_00", "aa_29"] {
        assert!(prompt.contains(&format!("- {name}: ")), "{name}: {prompt}");
    }

    let answer = many.ask("FIND_TOOL:notion_search").await?;
    assert!(answer.contains("The tool returned TOOL_OK."), "{answer}");
    assert_eq!(many.mock.calls.load(Ordering::SeqCst), 1);
    assert_eq!(many.offered()?, ["find_tools", "notion_search"]);
    Ok(())
}

#[tokio::test]
async fn a_tool_that_was_looked_up_still_asks_for_approval() -> TestResult {
    let Some(many) = Many::new().await? else {
        return Ok(());
    };
    many.attach(json!({})).await?;
    let answer = many.ask("FIND_TOOL:notion_search").await?;
    assert!(answer.contains("approval_required"), "{answer}");
    assert_eq!(many.mock.calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn tools_switched_off_are_neither_named_nor_found() -> TestResult {
    let Some(many) = Many::new().await? else {
        return Ok(());
    };
    // Still a long list without this one.
    let search = tool_id(&many.synced, "notion-search")?;
    many.attach(json!({ search.to_string(): { "enabled": false } }))
        .await?;
    many.ask("FIND_TOOL:notion_search").await?;
    assert_eq!(many.offered()?, ["find_tools"]);
    let request = many.fixture.last_llm_request()?;
    assert!(!system_prompt(&request).contains("notion_search"));
    assert_eq!(many.mock.calls.load(Ordering::SeqCst), 0);

    // Few enough left: they are sent as they are, with nothing to look up.
    let mut off = serde_json::Map::new();
    for n in 0..30 {
        let tool = tool_id(&many.synced, &format!("aa_{n:02}"))?;
        off.insert(tool.to_string(), json!({ "enabled": false }));
    }
    many.attach(Value::Object(off)).await?;
    many.ask("hello").await?;
    assert_eq!(many.offered()?, ["notion_search"]);
    Ok(())
}
