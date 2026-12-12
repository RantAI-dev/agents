//! A server taken off an agent is not called for it any more, not even by an answer that was
//! already running or by an approval that was already waiting. Each refusal sits next to the same
//! call going through when nothing changed.
use super::*;
use std::time::Duration;

/// What happens to the agent between picking its tools and calling one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Nothing,
    Detach,
    DetachAndReattach,
    AttachAndDetach,
    SwitchOff,
    SwitchToolOff,
    AskFirst,
}

struct Desk {
    fixture: Fixture,
    mock: Arc<MockMcp>,
    server: Uuid,
    tool: Uuid,
}

impl Desk {
    async fn new() -> TestResult<Option<Self>> {
        let Some(fixture) = Fixture::new().await? else {
            return Ok(None);
        };
        let (base, mock) = spawn_mcp().await?;
        let (server, _) = fixture.create_server(&base, "tenant_service").await?;
        let synced = fixture.sync(server).await?;
        let tool = tool_id(&synced, "notion-search")?;
        fixture
            .patch_tool(
                server,
                tool,
                json!({ "approvalPolicy": "automatic", "capabilityClassification": "read_only" }),
            )
            .await?;
        Ok(Some(Self {
            fixture,
            mock,
            server,
            tool,
        }))
    }

    fn calls(&self) -> usize {
        self.mock.calls.load(Ordering::SeqCst)
    }

    fn profile(&self, agent: Uuid) -> String {
        format!("/v1/agents/{agent}/mcp-profiles/{}", self.server)
    }

    async fn agent(&self, tool_ids: &[Uuid]) -> TestResult<Uuid> {
        let f = &self.fixture;
        let agent = f
            .expect(
                Method::POST,
                "/v1/agents",
                &f.admin,
                Some(json!({
                    "name": "Desk",
                    "systemPrompt": "Use Notion.",
                    "toolIds": tool_ids,
                    "status": "published"
                })),
                StatusCode::OK,
            )
            .await?;
        id(&agent)
    }

    /// A published agent with the server attached and this approval choice.
    async fn attached(&self, hitl: &str) -> TestResult<Uuid> {
        let agent = self.agent(&[]).await?;
        self.put(agent, json!({ "isEnabled": true, "hitlPolicy": hitl }))
            .await?;
        Ok(agent)
    }

    async fn put(&self, agent: Uuid, body: Value) -> TestResult<()> {
        let f = &self.fixture;
        f.expect(
            Method::PUT,
            &self.profile(agent),
            &f.admin,
            Some(body),
            StatusCode::OK,
        )
        .await?;
        Ok(())
    }

    async fn apply(&self, agent: Uuid, change: Change) -> TestResult<()> {
        let tool = self.tool.to_string();
        match change {
            Change::Nothing => Ok(()),
            Change::SwitchOff => self.put(agent, json!({ "isEnabled": false })).await,
            Change::AskFirst => self.put(agent, json!({ "hitlPolicy": "ask" })).await,
            Change::SwitchToolOff => {
                self.put(
                    agent,
                    json!({ "toolOverrides": { tool: { "enabled": false } } }),
                )
                .await
            }
            Change::DetachAndReattach => {
                self.detach(agent).await?;
                self.put(
                    agent,
                    json!({ "isEnabled": true, "hitlPolicy": "automatic" }),
                )
                .await
            }
            Change::AttachAndDetach => {
                self.put(agent, json!({ "isEnabled": true })).await?;
                self.detach(agent).await
            }
            Change::Detach => self.detach(agent).await,
        }
    }

    async fn detach(&self, agent: Uuid) -> TestResult<()> {
        let f = &self.fixture;
        f.expect(
            Method::DELETE,
            &self.profile(agent),
            &f.admin,
            None,
            StatusCode::NO_CONTENT,
        )
        .await?;
        Ok(())
    }

    /// Asks the agent to use the tool, which must run at once.
    async fn ask(&self, agent: Uuid) -> TestResult<String> {
        self.answer_while(agent, Change::Nothing).await
    }

    /// Asks the agent to use the tool and makes the change once the model has been offered it.
    async fn answer_while(&self, agent: Uuid, change: Change) -> TestResult<String> {
        let f = &self.fixture;
        let chat = f.create_chat(&f.admin, Some(agent)).await?.to_string();
        if let Ok(mut seen) = f.llm.lock() {
            seen.clear();
        }
        let held = f.llm_hold.lock().await;
        let ask = f.expect_sse(
            &f.admin,
            &chat,
            json!({ "content": "USE_TOOL:notion_search do it" }),
        );
        let change_once_offered = async move {
            let offered = || {
                f.llm.lock().is_ok_and(|seen| {
                    seen.iter()
                        .flat_map(tool_names)
                        .any(|name| name.contains("notion_search"))
                })
            };
            tokio::time::timeout(Duration::from_secs(20), async {
                while !offered() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await?;
            self.apply(agent, change).await?;
            drop(held);
            TestResult::Ok(())
        };
        let (answer, changed) = tokio::join!(ask, change_once_offered);
        changed?;
        answer
    }
}

#[tokio::test]
async fn a_running_answer_stops_using_a_server_taken_off_its_agent() -> TestResult {
    let Some(desk) = Desk::new().await? else {
        return Ok(());
    };
    for (change, calls, seen) in [
        (Change::Nothing, 1, "TOOL_OK"),
        (Change::Detach, 0, "mcp_server_detached"),
        (Change::DetachAndReattach, 0, "mcp_server_detached"),
        (Change::SwitchOff, 0, "mcp_tool_disabled"),
        (Change::SwitchToolOff, 0, "mcp_tool_disabled"),
        (Change::AskFirst, 0, "approval_request"),
    ] {
        let agent = desk.attached("automatic").await?;
        let before = desk.calls();
        let answer = desk.answer_while(agent, change).await?;
        assert_eq!(desk.calls() - before, calls, "{change:?}: {answer}");
        let told = desk.fixture.last_llm_request()?.to_string();
        assert!(
            answer.contains(seen) || told.contains(seen),
            "{change:?} should show {seen}: {answer}"
        );
        if change == Change::DetachAndReattach {
            let before = desk.calls();
            desk.ask(agent).await?;
            assert_eq!(
                desk.calls() - before,
                1,
                "a new answer has the server again"
            );
        }
    }
    Ok(())
}

/// A version can list a tool itself, without a profile. An old detachment must not block a tool
/// that was picked after it, and a new one must.
#[tokio::test]
async fn a_tool_the_version_lists_is_held_to_detachments_since_the_turn_began() -> TestResult {
    let Some(desk) = Desk::new().await? else {
        return Ok(());
    };
    let f = &desk.fixture;
    let agent = desk.agent(&[desk.tool]).await?;
    let before = desk.calls();
    desk.answer_while(agent, Change::Nothing).await?;
    assert_eq!(desk.calls() - before, 1, "the listed tool runs");

    // No profile when the answer starts: only the mark can tell that the server went.
    let before = desk.calls();
    let answer = desk.answer_while(agent, Change::AttachAndDetach).await?;
    assert_eq!(desk.calls() - before, 0, "detached meanwhile: {answer}");
    let told = f.last_llm_request()?.to_string();
    assert!(told.contains("mcp_server_detached"), "{told}");

    let before = desk.calls();
    let (status, text) = f
        .request(
            Method::POST,
            &format!("/v1/agents/{agent}/test"),
            &f.admin,
            Some(json!({
                "content": "USE_TOOL:notion_search do it",
                "draftOverride": { "toolIds": [desk.tool] }
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(
        desk.calls() - before,
        1,
        "a draft that lists it again can be tested: {text}"
    );

    f.expect(
        Method::PATCH,
        &format!("/v1/agents/{agent}"),
        &f.admin,
        Some(json!({ "toolIds": [desk.tool], "publish": true })),
        StatusCode::OK,
    )
    .await?;
    let before = desk.calls();
    desk.ask(agent).await?;
    assert_eq!(desk.calls() - before, 1, "published again after the detach");
    Ok(())
}

#[tokio::test]
async fn an_approval_does_not_outlive_the_agents_server() -> TestResult {
    let Some(desk) = Desk::new().await? else {
        return Ok(());
    };
    let f = &desk.fixture;
    for (change, refusal) in [
        (Change::Nothing, None),
        (Change::Detach, Some("mcp_server_detached")),
        (Change::DetachAndReattach, Some("mcp_server_detached")),
        (Change::SwitchOff, Some("mcp_tool_disabled")),
        (Change::SwitchToolOff, Some("mcp_tool_disabled")),
    ] {
        // Approving can run the call at once, or leave it for a second request.
        for at_once in [true, false] {
            let case = format!("{change:?}, at once: {at_once}");
            let agent = desk.attached("ask").await?;
            // An earlier detachment, so the approval has to keep which one it knew about.
            desk.detach(agent).await?;
            desk.put(agent, json!({ "isEnabled": true, "hitlPolicy": "ask" }))
                .await?;
            let asked = desk.answer_while(agent, Change::Nothing).await?;
            assert!(asked.contains("approval_request"), "{case}: {asked}");
            let pending = f
                .expect(
                    Method::GET,
                    "/v1/mcp/requests?state=pending",
                    &f.admin,
                    None,
                    StatusCode::OK,
                )
                .await?;
            let rows = pending.get("data").and_then(Value::as_array);
            assert_eq!(rows.map(Vec::len), Some(1), "{case}: {pending}");
            let request = rows
                .and_then(|rows| rows.first())
                .ok_or("no pending request")?;
            let path = format!("/v1/mcp/requests/{}", id(request)?);

            let decision = format!("{path}/decision");
            let decide = || {
                f.request(
                    Method::POST,
                    &decision,
                    &f.admin,
                    Some(json!({ "decision": "approved", "execute": at_once })),
                )
            };
            let before = desk.calls();
            let (status, text) = if at_once {
                desk.apply(agent, change).await?;
                decide().await?
            } else {
                let (status, text) = decide().await?;
                assert_eq!(status, StatusCode::OK, "{case}: {text}");
                desk.apply(agent, change).await?;
                f.request(
                    Method::POST,
                    &format!("{path}/execute"),
                    &f.admin,
                    Some(json!({})),
                )
                .await?
            };
            match refusal {
                None => assert_eq!(status, StatusCode::OK, "{case}: {text}"),
                Some(code) => {
                    assert_eq!(status, StatusCode::FORBIDDEN, "{case}: {text}");
                    assert!(text.contains(code), "{case}: {text}");
                }
            }
            let expected = usize::from(refusal.is_none());
            assert_eq!(desk.calls() - before, expected, "{case}: {text}");
        }
    }
    Ok(())
}

/// Before the call goes out the server is asked for its tools, and can take its time.
#[tokio::test]
async fn a_server_detached_while_its_tools_are_checked_is_not_called() -> TestResult {
    let Some(desk) = Desk::new().await? else {
        return Ok(());
    };
    for (change, calls) in [(Change::Nothing, 1), (Change::Detach, 0)] {
        let agent = desk.attached("automatic").await?;
        // A finished call empties the cached list, so the next one asks for it.
        desk.ask(agent).await?;
        let (before, lists) = (desk.calls(), desk.mock.lists.load(Ordering::SeqCst));
        let held = desk.mock.list_hold.lock().await;
        let change_once_listing = async {
            tokio::time::timeout(Duration::from_secs(20), async {
                while desk.mock.lists.load(Ordering::SeqCst) == lists {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await?;
            desk.apply(agent, change).await?;
            drop(held);
            TestResult::Ok(())
        };
        let (answer, changed) = tokio::join!(desk.ask(agent), change_once_listing);
        changed?;
        let answer = answer?;
        assert_eq!(desk.calls() - before, calls, "{change:?}: {answer}");
        if change == Change::Detach {
            let told = desk.fixture.last_llm_request()?.to_string();
            assert!(told.contains("mcp_server_detached"), "{told}");
        }
    }
    Ok(())
}
