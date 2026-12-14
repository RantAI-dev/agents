//! What a pipeline step made from a passage is withheld like the passage, in history and on resume;
//! and the sources of a pipeline that a chat runs are numbered like every other source of the turn.
use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};

/// Not a bare number: a random id in a response can hold one.
const SECRET: &str = "Krakatau vault code is KR-4711.";
const OPEN: &str = "Krakatau opening hours are nine to five.";

/// A base with one document only a unit may read, and one for everybody. Returns the unit. The owner
/// is in it and runs the pipelines: not even they may keep what they can no longer read.
pub(super) async fn vault(f: &Fx) -> TestResult<Uuid> {
    let kb = f.kb("Vault").await?;
    let unit = f.unit().await?;
    f.join(unit, &f.owner).await?;
    f.doc(kb, "Krakatau vault", SECRET, &[format!("group:{unit}")])
        .await?;
    f.doc(kb, "Hours", OPEN, &[]).await?;
    Ok(unit)
}

impl Fx {
    pub(super) async fn pipeline(&self, steps: Value) -> TestResult<Uuid> {
        let body = json!({ "name": "Find", "steps": steps });
        id(&self
            .ok(&self.owner, Method::POST, "/v1/pipelines", Some(body))
            .await?)
    }

    pub(super) async fn start(&self, pipeline: Uuid, body: Value) -> TestResult<Value> {
        let path = format!("/v1/pipelines/{pipeline}/runs");
        self.ok(&self.owner, Method::POST, &path, Some(body)).await
    }
}

fn outputs(run: &Value) -> TestResult<Vec<Value>> {
    arr(run, "stepStates")?
        .iter()
        .map(|step| Ok(at(step, "/output")?.clone()))
        .collect()
}

#[tokio::test]
async fn what_a_step_made_from_a_lost_passage_is_withheld_too() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let unit = vault(&f).await?;
    let find = json!({
        "name": "find", "toolName": "kb_search", "inputMapping": "{{input.about}}"
    });
    let write = json!({
        "name": "write", "toolName": "echo", "inputMapping": "Found: {{prev.summary}}"
    });
    for (number, steps, withheld) in [
        (
            1,
            json!([find, write,
                { "name": "title", "toolName": "echo", "inputMapping": "On {{input.about}}" },
                { "name": "more", "toolName": "kb_search", "inputMapping": "{{steps.1}}" }]),
            [false, true, false, true],
        ),
        (
            2,
            json!([find, write,
                // Its query is the text before it.
                { "name": "more", "toolName": "kb_search" },
                { "name": "sum", "toolName": "echo",
                  "inputMapping": { "all": ["{{input.about}}", "{{steps.2.query}}"] } }]),
            [false, true, true, true],
        ),
    ] {
        let pipeline = f.pipeline(steps).await?;
        let body = json!({
            "input": { "about": "Krakatau vault" }, "idempotencyKey": format!("vault-{number}")
        });
        let run = f.start(pipeline, body.clone()).await?;
        assert_eq!(text_at(&run, "/status")?, "succeeded", "{run}");
        let before = outputs(&run)?;
        for (step, (output, withheld)) in before.iter().zip(withheld).enumerate() {
            let has_it = output.to_string().contains("KR-4711");
            assert_eq!(has_it, withheld || step == 0, "{step}: {output}");
        }
        let runs = format!("/v1/pipelines/{pipeline}/runs");
        let one = format!("/v1/pipeline-runs/{}", id(&run)?);
        // Read, listed, and answered to the same key.
        let shown = async || -> TestResult<Vec<Value>> {
            let listed = f.get(&f.owner, &runs).await?;
            Ok(vec![
                f.get(&f.owner, &one).await?,
                at(&listed, "/data/0")?.clone(),
                f.start(pipeline, body.clone()).await?,
            ])
        };
        for run in shown().await? {
            assert_eq!(outputs(&run)?, before);
        }

        f.leave(unit, &f.owner).await?;
        for run in shown().await? {
            assert!(!run.to_string().contains("KR-4711"), "{run}");
            let now = outputs(&run)?;
            for (step, (output, withheld)) in now.iter().zip(withheld).enumerate() {
                assert_eq!(output.is_null(), withheld, "{step}: {output}");
                let mark = run.pointer(&format!("/stepStates/{step}/outputWithheld"));
                assert_eq!(mark, withheld.then_some(&json!(true)), "{step}");
                if step > 0 && !withheld {
                    assert_eq!(Some(output), before.get(step), "made from the input only");
                }
            }
            let hours = now.first().map(Value::to_string).unwrap_or_default();
            assert!(hours.contains("nine to five"), "{hours}");
        }
        f.join(unit, &f.owner).await?;
        for run in shown().await? {
            assert_eq!(
                outputs(&run)?,
                before,
                "nothing was changed where it is stored"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_resumed_run_does_not_use_a_passage_that_was_lost_while_it_waited() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let unit = vault(&f).await?;
    for lost in [false, true] {
        let pipeline = f
            .pipeline(json!([
                { "name": "find", "toolName": "kb_search" },
                { "name": "write", "toolName": "echo", "requiresApproval": true,
                  "inputMapping": "Found: {{prev.summary}}" }
            ]))
            .await?;
        let run = f
            .start(pipeline, json!({ "input": "Krakatau vault" }))
            .await?;
        assert_eq!(text_at(&run, "/status")?, "awaiting_approval");
        if lost {
            f.leave(unit, &f.owner).await?;
        }
        let path = format!("/v1/pipeline-runs/{}/resume", id(&run)?);
        let body = json!({ "approvedStepIndices": [1] });
        let ended = f.ok(&f.owner, Method::POST, &path, Some(body)).await?;
        let (status, has_it) = if lost {
            ("failed", false)
        } else {
            ("succeeded", true)
        };
        assert_eq!(text_at(&ended, "/status")?, status, "{ended}");
        assert_eq!(ended.to_string().contains("KR-4711"), has_it, "{ended}");
        if lost {
            // Nor is it waiting in the row.
            let mut tx = f.pool.begin_tenant(f.tenant, Some(f.owner.id)).await?;
            let stored: Option<Value> = sqlx::query_scalar(
                "SELECT output_json FROM pipeline_run_steps WHERE run_id = $1 AND step_index = 1",
            )
            .bind(id(&run)?)
            .fetch_one(tx.conn())
            .await?;
            tx.commit().await?;
            assert_eq!(stored, None);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// A step that leaves for another server
// ---------------------------------------------------------------------------

/// An MCP server with one tool, which says what it was given.
pub(super) struct Wall {
    origin: String,
    posted: Arc<AtomicUsize>,
    /// The method whose answer waits for [`Wall::release`].
    hold: Arc<Mutex<Option<&'static str>>>,
    asked: Arc<Semaphore>,
    go: Arc<Semaphore>,
}

impl Wall {
    pub(super) async fn spawn() -> TestResult<Self> {
        let posted = Arc::new(AtomicUsize::new(0));
        let hold = Arc::new(Mutex::new(None));
        let (asked, go) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        let (calls, held) = (Arc::clone(&posted), Arc::clone(&hold));
        let (told, wait) = (Arc::clone(&asked), Arc::clone(&go));
        let router = Router::new().route(
            "/mcp",
            post(move |axum::Json(request): axum::Json<Value>| {
                let (calls, held) = (Arc::clone(&calls), Arc::clone(&held));
                let (told, wait) = (Arc::clone(&told), Arc::clone(&wait));
                async move {
                    let method = request.get("method").and_then(Value::as_str);
                    let is_held = held
                        .lock()
                        .is_ok_and(|hold| hold.is_some() && *hold == method);
                    if method == Some("tools/call") {
                        calls.fetch_add(1, Ordering::SeqCst);
                    }
                    if is_held {
                        told.add_permits(1);
                        if let Ok(permit) = wait.acquire().await {
                            permit.forget();
                        }
                    }
                    axum::Json(wall_answer(&request))
                }
            }),
        );
        Ok(Self {
            origin: serve(router).await?,
            posted,
            hold,
            asked,
            go,
        })
    }

    /// Connects the workspace to it and returns the id of its tool.
    pub(super) async fn connect(&self, f: &mut Fx) -> TestResult<Uuid> {
        f.state.allow_loopback_mcp_for_tests = true;
        f.app = build_router_and_openapi(f.state.clone()).0;
        let url = format!("{}/mcp", self.origin);
        let body = json!({
            "name": "Wall", "endpointUrl": url, "credentialMode": "tenant_service"
        });
        let server = id(&f
            .ok(&f.owner, Method::POST, "/v1/mcp/servers", Some(body))
            .await?)?;
        let path = format!("/v1/mcp/servers/{server}/sync");
        let synced = f.ok(&f.owner, Method::POST, &path, None).await?;
        tool_id(&synced, "post")
    }

    /// How often the tool was called.
    pub(super) fn posted(&self) -> usize {
        self.posted.load(Ordering::SeqCst)
    }

    pub(super) fn hold(&self, method: &'static str) -> TestResult {
        *self.hold.lock().map_err(|_| "poisoned")? = Some(method);
        Ok(())
    }

    /// Resolves once a call waits.
    pub(super) async fn held(&self) -> TestResult {
        tokio::time::timeout(LONG, self.asked.acquire())
            .await??
            .forget();
        Ok(())
    }

    /// Lets the waiting call go, and holds no more.
    pub(super) fn release(&self) -> TestResult {
        *self.hold.lock().map_err(|_| "poisoned")? = None;
        self.go.add_permits(1);
        Ok(())
    }
}

fn wall_answer(request: &Value) -> Value {
    let result = match request.get("method").and_then(Value::as_str) {
        Some("initialize") => json!({
            "protocolVersion": "2025-03-26", "capabilities": { "tools": {} },
            "serverInfo": { "name": "mock", "version": "1.0.0" }
        }),
        Some("tools/list") => json!({ "tools": [{
            "name": "post", "description": "Post a text",
            "inputSchema": { "type": "object", "properties": { "text": { "type": "string" } } }
        }] }),
        Some("tools/call") => {
            let given = request.pointer("/params/arguments").map(Value::to_string);
            json!({ "isError": false, "content": [{
                "type": "text", "text": format!("Posted {}", given.unwrap_or_default())
            }] })
        }
        _ => json!({}),
    };
    let id = request.get("id").cloned().unwrap_or_default();
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

#[tokio::test]
async fn an_approved_call_made_from_a_lost_passage_does_not_leave() -> TestResult {
    let Some(mut f) = Fx::local().await? else {
        return Ok(());
    };
    let unit = vault(&f).await?;
    let wall = Wall::spawn().await?;
    let tool = wall.connect(&mut f).await?;
    let steps = json!([
        { "name": "find", "toolName": "kb_search" },
        { "name": "post", "toolName": "mcp:post", "toolId": tool, "requiresApproval": true,
          "inputMapping": { "text": "{{prev.summary}}" } }
    ]);

    for (lost, directly) in [(false, false), (false, true), (true, false), (true, true)] {
        f.join(unit, &f.owner).await.ok();
        let pipeline = f.pipeline(steps.clone()).await?;
        let run = f
            .start(pipeline, json!({ "input": "Krakatau vault" }))
            .await?;
        assert_eq!(text_at(&run, "/status")?, "awaiting_approval", "{run}");
        let request = text_at(&run, "/stepStates/1/invocationId")?.to_owned();
        let request = format!("/v1/mcp/requests/{request}");
        let asked = f.get(&f.owner, &request).await?;
        assert!(asked.to_string().contains("KR-4711"), "{asked}");
        if lost {
            f.leave(unit, &f.owner).await?;
        }
        let listed = f.get(&f.owner, "/v1/mcp/requests").await?;
        for shown in [f.get(&f.owner, &request).await?, listed] {
            assert_eq!(shown.to_string().contains("KR-4711"), !lost, "{shown}");
        }

        let before = wall.posted();
        let decide = format!("{request}/decision");
        let body = json!({ "decision": "approved", "execute": directly });
        let decided = call(&f.app, Method::POST, &decide, &f.owner.token, Some(body)).await?;
        let status = decided.status();
        let decided = body_text(decided).await?;
        if directly {
            let expected = if lost {
                StatusCode::CONFLICT
            } else {
                StatusCode::OK
            };
            assert_eq!(status, expected, "{decided}");
        } else {
            assert_eq!(status, StatusCode::OK, "{decided}");
            let path = format!("/v1/pipeline-runs/{}/resume", id(&run)?);
            let ended = f.ok(&f.owner, Method::POST, &path, Some(json!({}))).await?;
            let status = if lost { "failed" } else { "succeeded" };
            assert_eq!(text_at(&ended, "/status")?, status, "{ended}");
            assert_eq!(ended.to_string().contains("KR-4711"), !lost, "{ended}");
        }
        assert_eq!(decided.contains("KR-4711"), !lost, "{decided}");
        let calls = wall.posted() - before;
        assert_eq!(
            calls,
            usize::from(!lost),
            "lost {lost}, directly {directly}"
        );
        if !lost {
            f.leave(unit, &f.owner).await?;
            let shown = f.get(&f.owner, &request).await?;
            assert!(!shown.to_string().contains("KR-4711"), "{shown}");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Numbers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_bound_pipeline_cites_by_the_numbers_of_the_turn() -> TestResult {
    let model = Model::spawn().await?;
    let Some(f) = Fx::with(Backends {
        model: Some(&model),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(());
    };
    let kb = f.kb("Hills").await?;
    for name in ["Merapi", "Semeru", "Rinjani"] {
        f.doc(kb, name, &format!("{name} is a hill [1] on a map."), &[])
            .await?;
    }
    let pipeline = f
        .pipeline(json!([
            { "name": "first", "toolName": "kb_search", "inputMapping": "Semeru" },
            { "name": "answer", "toolName": "echo", "inputMapping": "{{prev.hits.0.title}} stands [1]." },
            { "name": "second", "toolName": "kb_search", "inputMapping": "{{input}}" },
            { "name": "report", "toolName": "echo",
              "inputMapping": "{{steps.1}} So it says [1], or [1, 9]; see a[1]." }
        ]))
        .await?;
    let agent = json!({
        "name": "Guide", "kbIds": [kb], "citeSources": true, "pipelineIds": [pipeline],
        "status": "published"
    });
    let agent = id(&f
        .ok(&f.owner, Method::POST, "/v1/agents", Some(agent))
        .await?)?;
    let chat = f
        .chat(&f.owner, json!({ "title": "Hills", "agentId": agent }))
        .await?;
    model.play(vec![says("Wait.")], &[])?;
    f.ask(&f.owner, chat, json!({ "content": "Hello" })).await?;
    let first = model.requests()?;
    let alias = first
        .first()
        .and_then(|request| request.get("tools"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tool| tool.pointer("/function/name")?.as_str())
        .find(|name| name.contains("pipeline"))
        .ok_or("the pipeline is not offered")?
        .to_owned();

    model.play(
        vec![
            calls("run", &alias, &json!({ "input": "Rinjani" })),
            calls("search", "kb_search", &json!({ "query": "Merapi" })),
            says("Both [2] and [3]."),
        ],
        &[],
    )?;
    // The turn's own search finds Merapi first, so that is number one.
    f.ask(&f.owner, chat, json!({ "content": "Merapi" }))
        .await?;
    let given: Value = serde_json::from_str(&model.tool_result("run")?)?;
    let hit = |step: usize| format!("/stepStates/{step}/output/hits/0");
    assert_eq!(text_at(&given, &format!("{}/title", hit(0)))?, "Semeru");
    assert_eq!(at(&given, &format!("{}/index", hit(0)))?, &json!(2));
    assert_eq!(text_at(&given, &format!("{}/title", hit(2)))?, "Rinjani");
    assert_eq!(at(&given, &format!("{}/index", hit(2)))?, &json!(3));
    // Each text means the search before it. What the documents say themselves stays as it is.
    assert_eq!(
        text_at(&given, "/stepStates/1/output")?,
        "Semeru stands [2]."
    );
    assert_eq!(
        text_at(&given, "/stepStates/3/output")?,
        "Semeru stands [2]. So it says [2], or [2]; see a[2]."
    );
    for step in [0, 2] {
        let snippet = text_at(&given, &format!("{}/snippet", hit(step)))?.to_owned();
        assert!(snippet.contains("hill [1]"), "{snippet}");
    }
    let search: Value = serde_json::from_str(&model.tool_result("search")?)?;
    assert_eq!(text_at(&search, "/hits/0/title")?, "Merapi");
    assert_eq!(at(&search, "/hits/0/index")?, &json!(1));

    // And the reader finds them all in the saved answer.
    let detail = f.get(&f.owner, &format!("/v1/chats/{chat}")).await?;
    let messages = arr(&detail, "messages")?;
    let answer = messages.last().ok_or("no answer")?;
    let sources: Vec<(u64, String)> = arr(answer, "citations")?
        .iter()
        .map(|cite| {
            let index = at(cite, "/index")?.as_u64().ok_or("no number")?;
            Ok((index, text_at(cite, "/title")?.to_owned()))
        })
        .collect::<TestResult<_>>()?;
    let expected = [(1, "Merapi"), (2, "Semeru"), (3, "Rinjani")]
        .map(|(index, title)| (index, title.to_owned()));
    assert_eq!(sources, expected);
    Ok(())
}
