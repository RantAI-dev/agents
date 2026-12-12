//! What a turn leaves behind when it does not end well: memory cards, telemetry rows, approvals and
//! the run itself. Nothing of a stopped turn may be remembered, and nobody is asked to approve a
//! call for an answer that is over.
//!
//! Proof-of-failure (each guard removed once and seen RED):
//!
//! | mutation | test that fails |
//! |---|---|
//! | a stopped or failed turn applies its changes, or a tool commits them at once | `only_a_completed_turn_changes_the_memory` |
//! | a tool does not see the changes before it | `a_later_memory_tool_sees_what_the_turn_changed` |
//! | a call the turn left is not recorded | `a_call_that_outlives_the_turn_is_recorded_as_it_came_out` |
//! | the run row is not asked before an approval is shown | `an_approval_that_appears_right_after_a_stop_is_withdrawn` |
//! | and neither is an approval nobody received withdrawn | `an_approval_that_appears_after_the_turn_ended_is_withdrawn` |
//! | the pipeline run, or its approval, is left waiting | `a_pipeline_that_pauses_after_a_stop_is_cancelled_with_its_approval` |
//! | an unfinished answer keeps its agent version | `only_a_finished_answer_can_be_scored` |
//! | a deleted or an expired chat counts as live | `a_run_ends_with_its_chat_and_can_no_longer_be_read` |
use super::*;

use tokio::sync::Semaphore;

// ---------------------------------------------------------------------------
// Memory cards
// ---------------------------------------------------------------------------

fn save(title: &str) -> Say {
    Say::Call(
        "memory_save",
        json!({"section": "topics", "title": title, "summary": "a drink", "content": "Likes it."}),
    )
}

fn forget(title: &str) -> Say {
    Say::Call("memory_forget", json!({"query": title}))
}

fn recall(query: &str) -> Say {
    Say::Call("recall_memory", json!({"query": query}))
}

impl Fx {
    async fn cards(&self, app: &Router) -> TestResult<Vec<String>> {
        let page = json_expect(
            app,
            Method::GET,
            "/v1/memories",
            &self.me.token,
            None,
            StatusCode::OK,
        )
        .await?;
        let mut titles = Vec::new();
        for card in arr(&page, "data")? {
            titles.push(str_at(&card, "/title")?.to_owned());
        }
        titles.sort_unstable();
        Ok(titles)
    }

    async fn card(&self, app: &Router, title: &str) -> TestResult {
        json_expect(
            app,
            Method::POST,
            "/v1/memories",
            &self.me.token,
            Some(json!({"section": "topics", "title": title, "summary": "", "content": "x"})),
            StatusCode::CREATED,
        )
        .await?;
        Ok(())
    }
}

/// The turn saves Tea and deletes Coffee, and then ends in one of three ways.
#[tokio::test]
async fn only_a_completed_turn_changes_the_memory() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let token = &fx.me.token;
    let changes = |end: Vec<Say>| vec![vec![save("Tea")], vec![forget("Coffee")], end];
    let script = [
        changes(vec![text(HALF), Say::Wait(LONG)]),
        changes(vec![text(HALF), Say::Break]),
        changes(vec![text(HALF)]),
    ]
    .concat();
    let stub = stub(Duration::ZERO, script, Vec::new()).await?;
    let app = fx.server(Some(&stub), None)?;
    fx.card(&app, "Coffee").await?;

    let chat = fx.chat(&app).await?;
    let run = Uuid::now_v7();
    let body = json!({"content": "Tea from now on", "runId": run});
    let mut live = Frames::of(ask(&app, token, chat, body).await?);
    let before = live.until("Half").await?;
    let shown = format!("{before:?}");
    assert!(
        shown.contains("Memory updated: Tea") && shown.contains("Forgot memory: Coffee"),
        "both tools ran: {shown}"
    );
    assert_eq!(
        fx.cards(&app).await?,
        ["Coffee"],
        "nothing before the turn ends"
    );
    stop(&app, token, chat, run).await?;
    assert_eq!(terminals(&live.rest().await?), ["cancelled"]);
    assert_eq!(fx.cards(&app).await?, ["Coffee"], "stopped");

    for (end, cards) in [("failed", ["Coffee"]), ("done", ["Tea"])] {
        let chat = fx.chat(&app).await?;
        let body = json!({"content": "Tea from now on"});
        let frames = Frames::of(ask(&app, token, chat, body).await?)
            .rest()
            .await?;
        assert_eq!(terminals(&frames), [end]);
        assert_eq!(fx.cards(&app).await?, cards, "{end}");
    }
    Ok(())
}

/// The tools of one turn see each other's changes although none is stored yet.
#[tokio::test]
async fn a_later_memory_tool_sees_what_the_turn_changed() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let script = vec![
        vec![save("Tea")],
        vec![recall("Tea")],
        vec![forget("Tea")],
        vec![recall("Tea")],
        vec![text("Never mind.")],
    ];
    let stub = stub(Duration::ZERO, script, Vec::new()).await?;
    let app = fx.server(Some(&stub), None)?;
    let chat = fx.chat(&app).await?;
    let question = json!({"content": "Tea, or not"});
    let frames = Frames::of(ask(&app, &fx.me.token, chat, question).await?)
        .rest()
        .await?;
    assert_eq!(terminals(&frames), ["done"]);
    let last: Value = serde_json::from_str(stub.asked().last().ok_or("no model call")?)?;
    let replies: Vec<String> = arr(&last, "messages")?
        .iter()
        .filter(|message| message.get("role").and_then(Value::as_str) == Some("tool"))
        .filter_map(|message| message.get("content").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    let [saved, found, forgotten, gone] = replies.as_slice() else {
        return Err(format!("four tools were called: {replies:?}").into());
    };
    assert!(
        saved.contains("stored when the answer is complete"),
        "{saved}"
    );
    assert!(found.contains("Likes it."), "{found}");
    assert!(forgotten.contains("\"deleted\":true"), "{forgotten}");
    assert!(!gone.contains("Likes it."), "{gone}");
    assert!(fx.cards(&app).await?.is_empty());
    Ok(())
}

// ---------------------------------------------------------------------------
// Calls that outlive the turn
// ---------------------------------------------------------------------------

/// An MCP server whose `slow_report` answers when the test lets it. `wire_money` needs approval.
struct Tools {
    url: String,
    called: Arc<AtomicUsize>,
    gate: Arc<Semaphore>,
}

async fn tools() -> TestResult<Tools> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let tools = Tools {
        url: format!("http://{}/mcp", listener.local_addr()?),
        called: Arc::default(),
        gate: Arc::new(Semaphore::new(0)),
    };
    let (called, gate) = (Arc::clone(&tools.called), Arc::clone(&tools.gate));
    let answer = move |axum::Json(request): axum::Json<Value>| {
        let (called, gate) = (Arc::clone(&called), Arc::clone(&gate));
        async move {
            let result = match request.get("method").and_then(Value::as_str) {
                Some("tools/list") => {
                    let tool = |name: &str| {
                        json!({"name": name, "description": name, "inputSchema": {
                            "type": "object", "properties": {"input": {"type": "string"}}
                        }})
                    };
                    json!({"tools": [tool("slow_report"), tool("wire_money")]})
                }
                Some("tools/call") => {
                    called.fetch_add(1, Ordering::SeqCst);
                    if let Ok(permit) = gate.acquire().await {
                        permit.forget();
                    }
                    json!({"isError": false, "content": [{"type": "text", "text": "REPORT"}]})
                }
                _ => json!({}),
            };
            axum::Json(json!({
                "jsonrpc": "2.0", "id": request.get("id").cloned(), "result": result
            }))
        }
    };
    let router = Router::new().route("/mcp", post(answer));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(tools)
}

impl Fx {
    async fn created(&self, app: &Router, path: &str, body: Value) -> TestResult<Value> {
        let res = call(app, Method::POST, path, &self.me.token, Some(body)).await?;
        let status = res.status();
        let body: Value = body_json(res).await?;
        assert!(status.is_success(), "{path}: {status} {body}");
        Ok(body)
    }

    /// An agent with both tools, and a pipeline that runs one after the other. Returns the agent
    /// and the id of `wire_money`.
    async fn agent(&self, app: &Router, tools: &Tools) -> TestResult<(Uuid, Uuid)> {
        let server = json!({
            "name": "Office", "endpointUrl": tools.url, "credentialMode": "tenant_service"
        });
        let server = id(&self.created(app, "/v1/mcp/servers", server).await?)?;
        let sync = format!("/v1/mcp/servers/{server}/sync");
        let synced = self.created(app, &sync, json!({})).await?;
        let mut ids = Vec::new();
        for name in ["slow_report", "wire_money"] {
            let tool = arr(&synced, "tools")?
                .into_iter()
                .find(|tool| tool.get("toolName").and_then(Value::as_str) == Some(name))
                .ok_or("a tool is missing")?;
            ids.push(id(&tool)?);
        }
        let [slow, ask] = ids.as_slice() else {
            return Err("two tools".into());
        };
        let mut tx = self
            .pool
            .begin_tenant(self.me.tenant, Some(self.me.user))
            .await?;
        sqlx::query(
            "UPDATE mcp_tools SET approval_policy = 'automatic', \
               capability_classification = 'read_only' WHERE id = $1",
        )
        .bind(slow)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let pipeline = json!({"name": "payday", "description": "Report, then pay", "steps": [
            {"name": "report", "toolName": "mcp:slow_report"},
            {"name": "pay", "toolName": "mcp:wire_money"}
        ]});
        let pipeline = id(&self.created(app, "/v1/pipelines", pipeline).await?)?;
        let agent = json!({
            "name": "Clerk", "systemPrompt": "Help.", "toolIds": [slow, ask],
            "pipelineIds": [pipeline], "status": "published"
        });
        Ok((id(&self.created(app, "/v1/agents", agent).await?)?, *ask))
    }

    async fn chat_with(&self, app: &Router, agent: Uuid) -> TestResult<Uuid> {
        id(&self
            .created(app, "/v1/chats", json!({"title": "Run", "agentId": agent}))
            .await?)
    }

    /// `(tool_kind, ok, approval_required)` of every telemetry row of the run.
    async fn telemetry(&self, run: Uuid) -> TestResult<Vec<(String, bool, bool)>> {
        let mut tx = self
            .pool
            .begin_tenant(self.me.tenant, Some(self.me.user))
            .await?;
        let rows = sqlx::query_as(
            "SELECT tool_kind, ok, approval_required FROM agent_tool_events WHERE run_id = $1",
        )
        .bind(run)
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// The rows once there is one, and then long enough for a second to show up.
    async fn settled_telemetry(&self, run: Uuid) -> TestResult<Vec<(String, bool, bool)>> {
        let deadline = Instant::now() + SOON;
        while self.telemetry(run).await?.is_empty() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        self.telemetry(run).await
    }

    /// `decision execution_state` of every approval this person was asked for.
    async fn approvals(&self) -> TestResult<Vec<String>> {
        let mut tx = self
            .pool
            .begin_tenant(self.me.tenant, Some(self.me.user))
            .await?;
        let rows = sqlx::query_scalar(
            "SELECT decision || ' ' || execution_state FROM mcp_invocations ORDER BY id",
        )
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

#[tokio::test]
async fn a_call_that_outlives_the_turn_is_recorded_as_it_came_out() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let call = || vec![Say::Call("slow_report", json!({"input": "x"}))];
    let stub = stub(
        Duration::ZERO,
        vec![call(), call(), vec![text("Done.")]],
        Vec::new(),
    )
    .await?;
    let tools = tools().await?;
    let app = fx.server(Some(&stub), None)?;
    let (agent, _) = fx.agent(&app, &tools).await?;

    let (chat, run) = (fx.chat_with(&app, agent).await?, Uuid::now_v7());
    let body = json!({"content": "Report", "runId": run});
    let mut live = Frames::of(ask(&app, &fx.me.token, chat, body).await?);
    reached(&tools.called, 1).await;
    assert_eq!(stop(&app, &fx.me.token, chat, run).await?, "cancelled");
    assert_eq!(terminals(&live.rest().await?), ["cancelled"]);
    assert_eq!(
        fx.telemetry(run).await?,
        [],
        "the call is still under way, so there is nothing to say about it"
    );
    tools.gate.add_permits(1);
    let succeeded = [("mcp".to_owned(), true, false)];
    assert_eq!(fx.settled_telemetry(run).await?, succeeded);

    // Control: the same call in a turn that waits for it.
    tools.gate.add_permits(1);
    let (chat, run) = (fx.chat_with(&app, agent).await?, Uuid::now_v7());
    let body = json!({"content": "Report", "runId": run});
    let frames = Frames::of(ask(&app, &fx.me.token, chat, body).await?)
        .rest()
        .await?;
    assert_eq!(terminals(&frames), ["done"]);
    assert_eq!(fx.settled_telemetry(run).await?, succeeded);
    Ok(())
}

/// `wait_for_the_end`: the approval appears after the turn has ended, or right after the Stop, when
/// the turn may not know of it yet.
async fn approval_after_a_stop(wait_for_the_end: bool) -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let call = || vec![Say::Call("wire_money", json!({"input": "x"}))];
    let stub = stub(
        Duration::ZERO,
        vec![call(), vec![text("Please approve.")], call()],
        Vec::new(),
    )
    .await?;
    let tools = tools().await?;
    let app = fx.server(Some(&stub), None)?;
    let (agent, wire_money) = fx.agent(&app, &tools).await?;

    // Control: in a turn that goes on, the person is asked and the request keeps waiting.
    let (chat, run) = (fx.chat_with(&app, agent).await?, Uuid::now_v7());
    let body = json!({"content": "Pay", "runId": run});
    let frames = Frames::of(ask(&app, &fx.me.token, chat, body).await?)
        .rest()
        .await?;
    assert_eq!(terminals(&frames), ["done"]);
    assert!(format!("{frames:?}").contains("invocationId"));
    assert_eq!(fx.approvals().await?, ["pending awaiting_decision"]);
    let asked = [("mcp".to_owned(), false, true)];
    assert_eq!(fx.settled_telemetry(run).await?, asked);

    // The request row refers to the tool, so holding the tool's row holds the request back.
    let mut hold = fx.pool.begin_tenant(fx.me.tenant, Some(fx.me.user)).await?;
    sqlx::query("SELECT id FROM mcp_tools WHERE id = $1 FOR UPDATE")
        .bind(wire_money)
        .execute(hold.conn())
        .await?;
    let (chat, run) = (fx.chat_with(&app, agent).await?, Uuid::now_v7());
    let body = json!({"content": "Pay", "runId": run});
    let mut live = Frames::of(ask(&app, &fx.me.token, chat, body).await?);
    loop {
        let frame = live.next().await?.ok_or("the stream ended early")?;
        if frame.event == "tool_call" {
            break;
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(stop(&app, &fx.me.token, chat, run).await?, "cancelled");
    let frames = if wait_for_the_end {
        let frames = live.rest().await?;
        hold.commit().await?;
        frames
    } else {
        hold.commit().await?;
        live.rest().await?
    };
    assert_eq!(terminals(&frames), ["cancelled"]);
    assert!(
        !format!("{frames:?}").contains("invocationId"),
        "{frames:?}"
    );
    assert_eq!(fx.settled_telemetry(run).await?, asked);
    assert_eq!(
        fx.approvals().await?,
        ["pending awaiting_decision", "expired denied"]
    );
    Ok(())
}

#[tokio::test]
async fn an_approval_that_appears_after_the_turn_ended_is_withdrawn() -> TestResult {
    approval_after_a_stop(true).await
}

#[tokio::test]
async fn an_approval_that_appears_right_after_a_stop_is_withdrawn() -> TestResult {
    approval_after_a_stop(false).await
}

#[tokio::test]
async fn a_pipeline_that_pauses_after_a_stop_is_cancelled_with_its_approval() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let tools = tools().await?;
    // The name the model sees is in the tool list of the first call.
    let probe = stub(Duration::ZERO, Vec::new(), Vec::new()).await?;
    let app = fx.server(Some(&probe), None)?;
    let (agent, _) = fx.agent(&app, &tools).await?;
    let chat = fx.chat_with(&app, agent).await?;
    Frames::of(ask(&app, &fx.me.token, chat, json!({"content": "Hello"})).await?)
        .rest()
        .await?;
    let seen: Value = serde_json::from_str(probe.asked().first().ok_or("no model call")?)?;
    let name = arr(&seen, "tools")?
        .iter()
        .filter_map(|tool| tool.pointer("/function/name").and_then(Value::as_str))
        .find(|name| name.contains("payday"))
        .ok_or("the pipeline is not offered")?
        .to_owned();
    let name: &'static str = Box::leak(name.into_boxed_str());

    let call = || vec![Say::Call(name, json!({"input": "x"}))];
    let stub = stub(
        Duration::ZERO,
        vec![call(), vec![text("Please approve.")], call()],
        Vec::new(),
    )
    .await?;
    let app = fx.server(Some(&stub), None)?;
    let runs = async || {
        let mut tx = fx.pool.begin_tenant(fx.me.tenant, Some(fx.me.user)).await?;
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT status FROM pipeline_runs ORDER BY created_at")
                .fetch_all(tx.conn())
                .await?;
        tx.commit().await?;
        TestResult::Ok(rows)
    };

    // Control: left alone, the pipeline waits for the person.
    tools.gate.add_permits(1);
    let (chat, run) = (fx.chat_with(&app, agent).await?, Uuid::now_v7());
    let body = json!({"content": "Payday", "runId": run});
    let frames = Frames::of(ask(&app, &fx.me.token, chat, body).await?)
        .rest()
        .await?;
    assert_eq!(terminals(&frames), ["done"]);
    let paused = [("pipeline".to_owned(), false, true)];
    assert_eq!(fx.settled_telemetry(run).await?, paused);
    assert_eq!(runs().await?, ["awaiting_approval"]);
    assert_eq!(fx.approvals().await?, ["pending awaiting_decision"]);

    let (chat, run) = (fx.chat_with(&app, agent).await?, Uuid::now_v7());
    let body = json!({"content": "Payday", "runId": run});
    let mut live = Frames::of(ask(&app, &fx.me.token, chat, body).await?);
    reached(&tools.called, 2).await;
    stop(&app, &fx.me.token, chat, run).await?;
    assert_eq!(terminals(&live.rest().await?), ["cancelled"]);
    assert_eq!(fx.telemetry(run).await?, []);
    tools.gate.add_permits(1);
    assert_eq!(fx.settled_telemetry(run).await?, paused);
    assert_eq!(runs().await?, ["awaiting_approval", "cancelled"]);
    assert_eq!(
        fx.approvals().await?,
        ["pending awaiting_decision", "expired denied"]
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// A chat that is gone
// ---------------------------------------------------------------------------

/// A deleted chat, and an incognito one whose time is up, end their running turn like a Stop does.
#[tokio::test]
async fn a_run_ends_with_its_chat_and_can_no_longer_be_read() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let token = &fx.me.token;
    for incognito in [false, true] {
        let stub = stub(
            Duration::ZERO,
            vec![
                vec![text("First answer.")],
                vec![text(HALF), Say::Wait(LONG)],
            ],
            Vec::new(),
        )
        .await?;
        let app = fx.server(Some(&stub), None)?;
        let chat = json!({"title": "Run", "isIncognito": incognito});
        let chat = id(&fx.created(&app, "/v1/chats", chat).await?)?;
        let finished = Uuid::now_v7();
        let body = json!({"content": "Before", "runId": finished});
        Frames::of(ask(&app, token, chat, body).await?)
            .rest()
            .await?;
        let running = Uuid::now_v7();
        let body = json!({"content": "Remember I like tea", "runId": running});
        let mut live = Frames::of(ask(&app, token, chat, body).await?);
        live.until("Half").await?;
        // Control: while the chat is there, both runs can be read.
        let mut follower = Frames::rejoin(&app, token, chat, running, None).await?;
        follower.until("Half").await?;
        let replayed = Frames::rejoin(&app, token, chat, finished, None)
            .await?
            .rest()
            .await?;
        assert_eq!(terminals(&replayed), ["done"]);

        let gone_at = Instant::now();
        if incognito {
            let mut tx = fx.pool.begin_tenant(fx.me.tenant, Some(fx.me.user)).await?;
            sqlx::query("UPDATE chat_sessions SET expires_at = now() WHERE id = $1")
                .bind(chat)
                .execute(tx.conn())
                .await?;
            tx.commit().await?;
        } else {
            let path = format!("/v1/chats/{chat}");
            let res = call(&app, Method::DELETE, &path, token, None).await?;
            assert_eq!(res.status(), StatusCode::NO_CONTENT);
        }
        for run in [finished, running] {
            let path = format!("/v1/chats/{chat}/runs/{run}/stream");
            let res = call(&app, Method::GET, &path, token, None).await?;
            assert_eq!(res.status(), StatusCode::NOT_FOUND);
        }
        assert_eq!(terminals(&live.rest().await?), ["failed"]);
        assert_eq!(terminals(&follower.rest().await?), ["failed"]);
        assert!(gone_at.elapsed() < SOON);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(stub.hung_up.load(Ordering::SeqCst), 1);
        assert_eq!(fx.run_row(running).await?.0, "failed");
        let stored = "SELECT count(*) FROM chat_messages m JOIN chat_runs r \
                      ON r.session_id = m.session_id WHERE r.id = $1";
        assert_eq!(fx.count(stored, running).await?, 2, "only the first turn");
        let jobs = "SELECT count(*) FROM memory_extraction_jobs j JOIN chat_runs r \
                    ON r.session_id = j.session_id WHERE r.id = $1";
        assert_eq!(
            fx.count(jobs, running).await?,
            i64::from(!incognito),
            "only the first turn"
        );
    }
    Ok(())
}

/// An answer cut short says nothing about how well the agent answers.
#[tokio::test]
async fn only_a_finished_answer_can_be_scored() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let token = &fx.me.token;
    let script = vec![
        vec![text(HALF)],
        vec![text(HALF), Say::Wait(LONG)],
        vec![text(HALF), Say::Break],
    ];
    let stub = stub(Duration::ZERO, script, Vec::new()).await?;
    let app = fx.server(Some(&stub), None)?;
    let desk = json!({"name": "Leave desk", "systemPrompt": "You are the leave desk."});
    let path = "/v1/agents";
    let desk = json_expect(&app, Method::POST, path, token, Some(desk), StatusCode::OK).await?;
    for (end, scored) in [
        ("done", StatusCode::NO_CONTENT),
        ("cancelled", StatusCode::NOT_FOUND),
        ("failed", StatusCode::NOT_FOUND),
    ] {
        let (chat, run) = (fx.chat(&app).await?, Uuid::now_v7());
        let body = json!({"content": "Question", "runId": run, "agentId": id(&desk)?});
        let mut live = Frames::of(ask(&app, token, chat, body).await?);
        live.until("Half").await?;
        if end == "cancelled" {
            stop(&app, token, chat, run).await?;
        }
        assert_eq!(terminals(&live.rest().await?), [end]);
        let stored = messages(&app, token, chat).await?;
        let answer = stored.get(1).ok_or("no stored answer")?;
        assert_eq!(str_at(answer, "/role")?, "assistant");
        let finished = scored == StatusCode::NO_CONTENT;
        assert_eq!(at(answer, "/canScore")?, &json!(finished), "{end}");
        let path = format!("/v1/chats/{chat}/messages/{}/score", id(answer)?);
        let helpful = Some(json!({"helpful": true}));
        let res = call(&app, Method::PUT, &path, token, helpful).await?;
        assert_eq!(res.status(), scored, "{end}");
    }
    Ok(())
}
