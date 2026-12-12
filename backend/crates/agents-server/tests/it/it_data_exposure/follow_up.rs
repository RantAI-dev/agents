//! The second round: paths around the four guarantees of the parent module.
use super::*;

/// Withdrawn as a whole under [`blocking_nik`].
fn leaking_reply() -> String {
    format!("the number is {NIK} ok")
}

fn is_decision_call(body: &Value) -> bool {
    !is_chat_call(body) && !is_memory_call(body) && !is_judge_call(body)
}

fn tool_replies(bodies: &[String]) -> TestResult<String> {
    let mut found = Vec::new();
    for body in bodies {
        let body: Value = serde_json::from_str(body)?;
        for message in arr(&body, "messages")? {
            if message.get("role").and_then(Value::as_str) == Some("tool") {
                found.push(message.to_string());
            }
        }
    }
    Ok(found.join("\n"))
}

impl Fixture {
    async fn excluded(&self, chat: Uuid) -> TestResult<Vec<bool>> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner.id))
            .await?;
        let rows = sqlx::query_scalar(
            "SELECT exclude_from_memory FROM chat_messages \
             WHERE session_id = $1 AND role = 'user' ORDER BY seq",
        )
        .bind(chat)
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// Delegates `server` to everyone in `grantee` and returns what `who` gets for a preview.
    async fn delegated_preview(
        &self,
        who: &Member,
        server: Uuid,
        grantee: TenantId,
    ) -> TestResult<String> {
        let mut tx = self.pool.begin_tenant(self.tenant, None).await?;
        let tool: Uuid = sqlx::query_scalar(
            "UPDATE mcp_tools SET is_delegated_enabled = true WHERE server_id = $1 RETURNING id",
        )
        .bind(server)
        .fetch_one(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO mcp_delegations \
               (id, tenant_id, server_id, owner_user_id, grantee_principal_kind, \
                grantee_principal_id) \
             VALUES ($1, $2, $3, $4, 'tenant', $5)",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant.as_uuid())
        .bind(server)
        .bind(self.owner.id.as_uuid())
        .bind(grantee.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        let preview = self
            .call(
                who,
                Method::POST,
                &format!("/v1/mcp/servers/{server}/tools/{tool}/preview"),
                Some(json!({"args": {}})),
                StatusCode::OK,
            )
            .await?;
        Ok(format!(
            "{} {}",
            at(&preview, "/status")?,
            at(&preview, "/error")?
        ))
    }

    async fn memory_jobs(&self, chat: Uuid) -> TestResult<i64> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner.id))
            .await?;
        let count =
            sqlx::query_scalar("SELECT count(*) FROM memory_extraction_jobs WHERE session_id = $1")
                .bind(chat)
                .fetch_one(tx.conn())
                .await?;
        tx.commit().await?;
        Ok(count)
    }
}

/// 1: a refused prompt never reaches the answering model later; a question whose answer was
/// withdrawn does, so that a follow-up still makes sense.
#[tokio::test]
async fn the_answering_model_never_reads_a_refused_prompt_again() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let mut policy = blocking_nik();
    policy.topics = topic_policy().topics;
    f.set_policy(&policy).await?;
    let chat = f.chat("history").await?;
    f.llm.set_reply("plain answer");
    f.turn(chat, json!({"content": "ORDINARY question"}))
        .await?;
    f.llm.refuse_next_topic();
    let refused = f
        .turn(chat, json!({"content": "TOPICREFUSED question"}))
        .await?;
    assert!(refused.contains("topic_policy"), "{refused}");
    let refused = f
        .turn(chat, json!({"content": format!("INPUTREFUSED {SECRET}")}))
        .await?;
    assert!(refused.contains("pii_input"), "{refused}");
    f.llm.set_reply(&leaking_reply());
    let withdrawn = f
        .turn(chat, json!({"content": "WITHDRAWN question"}))
        .await?;
    assert!(withdrawn.contains("pii_output"), "{withdrawn}");

    f.llm.set_reply("plain answer");
    f.llm.clear();
    f.turn(chat, json!({"content": "and then?"})).await?;
    let sent = f.llm.sent(is_chat_call);
    assert_eq!(sent.len(), 1);
    let sent = sent.join("");
    assert!(
        sent.contains("ORDINARY question") && sent.contains("plain answer"),
        "{sent}"
    );
    assert!(sent.contains("WITHDRAWN question"), "{sent}");
    assert!(
        !sent.contains("REFUSED"),
        "a refused prompt came back: {sent}"
    );
    assert!(!sent.contains("the number is"), "{sent}");
    Ok(())
}

/// 2: a withdrawn answer takes its question out of the summary, the title search and synthesis.
#[tokio::test]
async fn the_question_of_a_withdrawn_answer_is_not_remembered() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    f.set_policy(&blocking_nik()).await?;
    f.llm.set_reply("plain answer");
    let kept = f.chat("mangosteen plan").await?;
    f.turn(kept, json!({"content": "mangosteen plan for the harvest"}))
        .await?;
    f.llm.set_reply(&leaking_reply());
    let withdrawn = f.chat("durian budget").await?;
    let stream = f
        .turn(
            withdrawn,
            json!({"content": "durian budget is confidential"}),
        )
        .await?;
    assert!(stream.contains("pii_output"), "{stream}");

    assert_eq!(f.excluded(kept).await?, [false]);
    assert_eq!(f.excluded(withdrawn).await?, [true]);
    assert_eq!(
        f.summary(kept).await?.0.as_deref(),
        Some("mangosteen plan for the harvest")
    );
    let (text, tsv, _) = f.summary(withdrawn).await?;
    assert_eq!((text, tsv), (None, None));
    assert_eq!(f.memory_jobs(kept).await?, 1);
    assert_eq!(f.memory_jobs(withdrawn).await?, 0);

    f.llm.set_reply("plain answer");
    assert!(
        f.search_past_chats("mangosteen plan")
            .await?
            .contains(&kept.to_string())
    );
    for query in ["durian budget", "confidential"] {
        let found = f.search_past_chats(query).await?;
        assert!(!found.contains(&withdrawn.to_string()), "{query}: {found}");
    }

    // The title repeats the first message. Once that message is replaced, only later text counts.
    let edited = f.chat("rambutan budget").await?;
    for text in ["rambutan budget", "salak for everyone"] {
        f.turn(edited, json!({"content": text})).await?;
    }
    assert!(
        f.search_past_chats("rambutan")
            .await?
            .contains(&edited.to_string())
    );
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.owner.id)).await?;
    sqlx::query(
        "UPDATE chat_messages SET status = 'superseded' WHERE session_id = $1 AND seq <= 2",
    )
    .bind(edited)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "UPDATE chat_sessions SET summary_text = 'salak', \
           summary_tsv = to_tsvector('simple', 'salak') WHERE id = $1",
    )
    .bind(edited)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    assert!(
        f.search_past_chats("salak")
            .await?
            .contains(&edited.to_string())
    );
    let found = f.search_past_chats("rambutan").await?;
    assert!(!found.contains(&edited.to_string()), "{found}");
    Ok(())
}

/// 3: text that joins the request after the prompt was checked: saved cards, past chats, and the
/// search the model writes itself. What is stored stays as typed.
#[tokio::test]
async fn text_added_after_the_prompt_is_masked_too() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    f.call(
        &f.owner,
        Method::PATCH,
        "/v1/me/personalization",
        Some(json!({
            "sensitiveTopicsEnabled": true, "referencePastChatsEnabled": true,
            "nickname": format!("NICKTEXT {NIK}")
        })),
        StatusCode::OK,
    )
    .await?;
    f.call(
        &f.owner,
        Method::POST,
        "/v1/memories",
        Some(json!({
            "section": "topics", "title": "CARDTITLE",
            "summary": format!("CARDTEXT {NIK}"), "content": "x"
        })),
        StatusCode::CREATED,
    )
    .await?;
    let kb = f.knowledge_base().await?;
    let agent = f
        .agent(json!({
            "name": "Desk", "systemPrompt": "PROMPTFOR {{user_name}}.", "kbIds": [kb]
        }))
        .await?;

    // Saved cards and the member's own name, in a chat and in the author's test panel.
    let old = f.chat("langsat plan").await?;
    f.turn(old, json!({"content": format!("langsat owner {NIK}")}))
        .await?;
    f.stream(
        &f.owner,
        &format!("/v1/agents/{agent}/test"),
        json!({"content": "halo"}),
    )
    .await?;
    let sent = f.llm.sent(is_chat_call);
    assert_eq!(sent.len(), 2);
    for body in &sent {
        assert!(body.contains("CARDTEXT [NIK]"), "{body}");
        assert!(!body.contains(NIK), "a saved card left unmasked: {body}");
    }
    let named = |body: &String| body.contains("PROMPTFOR NICKTEXT [NIK]");
    assert!(sent.iter().any(named), "{sent:?}");

    // A past chat the search tool brings back.
    let found = f.search_past_chats("langsat").await?;
    assert!(found.contains("langsat owner [NIK]"), "{found}");
    assert!(found.contains(&old.to_string()), "ids must stay usable");
    assert!(
        !found.contains(NIK),
        "a past chat came back unmasked: {found}"
    );
    assert_eq!(
        f.summary(old).await?.0.as_deref(),
        Some(format!("langsat owner {NIK}").as_str())
    );

    // A knowledge search the model writes.
    f.take_kb_queries();
    f.llm.clear();
    f.llm
        .call_tool_once("kb_search", &json!({"query": format!("MODELQUERY {NIK}")}));
    f.stream(
        &f.owner,
        &format!("/v1/agents/{agent}/test"),
        json!({"content": "siapa pemiliknya?"}),
    )
    .await?;
    let sent = f.llm.sent(is_chat_call);
    assert!(!tool_replies(&sent)?.is_empty());
    // The next model step reads the call back; the NIK came from the model, not from the question.
    let sent = sent.join("\n");
    assert!(sent.contains("MODELQUERY [NIK]"), "{sent}");
    assert!(!sent.contains(NIK), "the call came back unmasked: {sent}");
    let queries = f.take_kb_queries().join("\n");
    assert!(queries.contains("MODELQUERY [NIK]"), "{queries}");
    assert!(
        !queries.contains(NIK),
        "the NIK reached the search: {queries}"
    );
    Ok(())
}

/// 5: the routes the first round left on "edit" alone, and the queued run that re-checks.
#[tokio::test]
async fn the_remaining_agent_writes_need_view_as_well_as_edit() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let editor = f
        .member("editor", &["agent.view", "agent.edit", "mcp_server.view"])
        .await?;
    let blind = f
        .member("blind", &["view", "agent.edit", "mcp_server.view"])
        .await?;
    let agent = f
        .agent(json!({"name": "Desk", "systemPrompt": "PROMPT_TEXT"}))
        .await?;
    let shared = f.mcp_server(&f.owner, "calendar").await?;
    let private = f.mcp_server(&f.owner, "payroll").await?;
    for who in [&editor, &blind] {
        f.grant_agent(agent, who, AccessLevel::Edit).await?;
        f.plant_grant("mcp_server", shared, ("user", who.id.as_uuid()))
            .await?;
    }
    let base = format!("/v1/agents/{agent}");
    let profile = |server: Uuid| format!("{base}/mcp-profiles/{server}");
    for server in [shared, private] {
        f.call(
            &f.owner,
            Method::PUT,
            &profile(server),
            Some(json!({})),
            StatusCode::OK,
        )
        .await?;
    }

    let test = format!("{base}/test");
    let ask = json!({"content": "halo"});
    f.call(
        &blind,
        Method::POST,
        &test,
        Some(ask.clone()),
        StatusCode::NOT_FOUND,
    )
    .await?;
    assert_eq!(f.llm.sent(|_| true), Vec::<String>::new());
    f.stream(&editor, &test, ask).await?;
    assert_eq!(f.llm.sent(is_chat_call).len(), 1);

    let cases = format!("{base}/evals/cases");
    let case = json!({"name": "a", "prompt": "hi", "forbiddenContains": ["zzz"]});
    f.call(
        &blind,
        Method::POST,
        &cases,
        Some(case.clone()),
        StatusCode::NOT_FOUND,
    )
    .await?;
    let case = id(&f
        .call(
            &editor,
            Method::POST,
            &cases,
            Some(case),
            StatusCode::CREATED,
        )
        .await?)?;

    // The run was allowed when it was queued; losing "view" before it starts stops it.
    let revoke = async |permissions: &[&str]| -> TestResult {
        let mut tx = f.pool.begin_tenant(f.tenant, None).await?;
        let permissions: Vec<String> = permissions.iter().map(ToString::to_string).collect();
        sqlx::query("UPDATE org_roles SET permissions = $1 WHERE slug = 'editor-role'")
            .bind(permissions)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
        Ok(())
    };
    f.llm.clear();
    let run = f.eval_run(&editor, agent).await?;
    assert_eq!(at(&run, "/status")?, "passed", "{run}");
    assert_eq!(f.llm.sent(is_chat_call).len(), 1);
    f.llm.clear();
    f.call(
        &editor,
        Method::POST,
        &format!("{base}/evals/run"),
        Some(json!({"trials": 1})),
        StatusCode::ACCEPTED,
    )
    .await?;
    revoke(&["view", "agent.edit"]).await?;
    assert!(run_next_eval_job_in_tenant(&f.state, Some(f.tenant)).await?);
    let run = f.latest_run(&f.owner, agent).await?;
    assert_eq!(at(&run, "/status")?, "error", "{run}");
    assert_eq!(at(&run, "/errorCode")?, "access_changed", "{run}");
    assert_eq!(f.llm.sent(|_| true), Vec::<String>::new());
    revoke(&["agent.view", "agent.edit", "mcp_server.view"]).await?;

    let delete_case = format!("{cases}/{case}");
    f.call(
        &blind,
        Method::DELETE,
        &delete_case,
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    let removed = call(&f.app, Method::DELETE, &delete_case, &editor.token, None).await?;
    assert!(removed.status().is_success(), "{}", removed.status());

    // A profile on a server the editor cannot see answers like one that does not exist.
    let hidden = f
        .call(
            &editor,
            Method::DELETE,
            &profile(private),
            None,
            StatusCode::NOT_FOUND,
        )
        .await?;
    let absent = f
        .call(
            &editor,
            Method::DELETE,
            &profile(Uuid::now_v7()),
            None,
            StatusCode::NOT_FOUND,
        )
        .await?;
    for field in ["/error/code", "/error/message"] {
        assert_eq!(at(&hidden, field)?, at(&absent, field)?);
    }
    f.call(
        &blind,
        Method::DELETE,
        &profile(shared),
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    let removed = call(
        &f.app,
        Method::DELETE,
        &profile(shared),
        &editor.token,
        None,
    )
    .await?;
    assert!(removed.status().is_success(), "{}", removed.status());
    let left = f
        .call(
            &f.owner,
            Method::GET,
            &format!("{base}/mcp-profiles"),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(arr(&left, "data")?.len(), 1);
    assert_eq!(at(&left, "/data/0/serverId")?, &json!(private));
    Ok(())
}

/// 6: a tool on a server the viewer cannot see is counted, never named.
#[tokio::test]
async fn tools_on_hidden_servers_are_counted_but_not_named() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let viewer = f.member("viewer", &["*"]).await?;
    let agent = f
        .agent(json!({
            "name": "Desk", "systemPrompt": "Be brief.", "status": "published"
        }))
        .await?;
    f.grant_agent(agent, &viewer, AccessLevel::View).await?;
    for name in ["calendar", "payroll", "ledger"] {
        let server = f.mcp_server(&f.owner, name).await?;
        if name == "calendar" {
            f.plant_grant("mcp_server", server, ("user", viewer.id.as_uuid()))
                .await?;
        }
        f.call(
            &f.owner,
            Method::PUT,
            &format!("/v1/agents/{agent}/mcp-profiles/{server}"),
            Some(json!({})),
            StatusCode::OK,
        )
        .await?;
    }
    let mut tx = f.pool.begin_tenant(f.tenant, None).await?;
    for (kind, tool, ok) in [
        ("mcp", "calendar_tool", true),
        ("mcp", "payroll_tool", true),
        ("mcp", "payroll_tool", false),
        ("mcp", "ledger_tool", true),
        ("kb", "kb_search", true),
    ] {
        sqlx::query(
            "INSERT INTO agent_tool_events \
               (id, tenant_id, agent_id, run_id, tool_kind, tool_name, ok, elapsed_ms) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, 10)",
        )
        .bind(Uuid::now_v7())
        .bind(f.tenant.as_uuid())
        .bind(agent)
        .bind(Uuid::now_v7())
        .bind(kind)
        .bind(tool)
        .bind(ok)
        .execute(tx.conn())
        .await?;
    }
    tx.commit().await?;

    type ToolRow = (String, bool, i64, i64);
    let analytics = async |who: &Member| -> TestResult<(Value, Vec<ToolRow>)> {
        let body = f
            .call(
                who,
                Method::GET,
                &format!("/v1/agents/{agent}/analytics"),
                None,
                StatusCode::OK,
            )
            .await?;
        let mut rows = Vec::new();
        for row in arr(&body, "byTool")? {
            rows.push((
                at(&row, "/toolName")?.as_str().unwrap_or("?").to_owned(),
                at(&row, "/nameHidden")?.as_bool().unwrap_or_default(),
                at(&row, "/calls")?.as_i64().unwrap_or_default(),
                at(&row, "/failedCalls")?.as_i64().unwrap_or_default(),
            ));
        }
        rows.sort();
        Ok((body, rows))
    };
    let row = |name: &str, hidden: bool, calls: i64, failures: i64| {
        (name.to_owned(), hidden, calls, failures)
    };
    assert_eq!(
        analytics(&f.owner).await?.1,
        [
            row("calendar_tool", false, 1, 0),
            row("kb_search", false, 1, 0),
            row("ledger_tool", false, 1, 0),
            row("payroll_tool", false, 2, 1),
        ]
    );
    let (body, rows) = analytics(&viewer).await?;
    assert_eq!(
        rows,
        [
            row("", true, 3, 1),
            row("calendar_tool", false, 1, 0),
            row("kb_search", false, 1, 0),
        ]
    );
    let body = body.to_string();
    assert!(
        !body.contains("payroll") && !body.contains("ledger"),
        "{body}"
    );

    // The routing card: the owner's decision call names all three, the viewer's only one.
    for (who, named) in [(&f.owner, true), (&viewer, false)] {
        let chat = id(&f
            .call(
                who,
                Method::POST,
                "/v1/chats",
                Some(json!({"title": "card"})),
                StatusCode::CREATED,
            )
            .await?)?;
        f.llm.clear();
        f.stream(
            who,
            &format!("/v1/chats/{chat}/messages"),
            json!({"content": "halo", "routing": "auto"}),
        )
        .await?;
        let sent = f.llm.sent(is_decision_call);
        assert_eq!(sent.len(), 1);
        let sent = sent.join("");
        assert!(sent.contains("calendar_tool"), "{sent}");
        assert_eq!(sent.contains("payroll_tool"), named, "{sent}");
        assert_eq!(sent.contains("ledger_tool"), named, "{sent}");
        assert_eq!(sent.contains("(+2 more)"), !named, "{sent}");
    }
    Ok(())
}

/// 6b: a server shared with a member who has a role stays in their list behind more than one page
/// of newer servers they cannot see, and behind as many that are shared with them too.
#[tokio::test]
async fn a_shared_server_is_not_pushed_out_by_hidden_ones() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let viewer = f.member("viewer", &["mcp_server.view"]).await?;
    let shared = f.mcp_server(&f.owner, "calendar").await?;
    f.plant_grant("mcp_server", shared, ("user", viewer.id.as_uuid()))
        .await?;
    let mut tx = f.pool.begin_tenant(f.tenant, None).await?;
    sqlx::query(
        "INSERT INTO mcp_servers \
           (id, tenant_id, name, endpoint_url, credential_mode, owner_user_id) \
         SELECT ('ffffffff' || substr(gen_random_uuid()::text, 9))::uuid, $1, 'hidden ' || n, \
                'https://hidden' || n || '.example.test/mcp', 'shared_individual', $2 \
         FROM generate_series(1, 501) AS n",
    )
    .bind(f.tenant.as_uuid())
    .bind(f.owner.id.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let page = f
        .call(
            &viewer,
            Method::GET,
            "/v1/mcp/servers",
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(arr(&page, "data")?.len(), 1, "{page}");
    assert_eq!(at(&page, "/data/0/id")?, &json!(shared));

    let mut tx = f.pool.begin_tenant(f.tenant, None).await?;
    sqlx::query(
        "INSERT INTO resource_grants \
           (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
         SELECT gen_random_uuid(), tenant_id, 'mcp_server', id, 'user', $2, 'view' FROM mcp_servers \
         WHERE tenant_id = $1 AND id <> $3",
    )
    .bind(f.tenant.as_uuid())
    .bind(viewer.id.as_uuid())
    .bind(shared)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let path = format!("/v1/mcp/servers?cursor={}", cursor_after(shared));
    let page = f
        .call(&viewer, Method::GET, &path, None, StatusCode::OK)
        .await?;
    assert_eq!(at(&page, "/data/0/id")?, &json!(shared), "{page}");
    Ok(())
}

/// The list runs newest first, so this cursor starts the page at `id` itself.
fn cursor_after(id: Uuid) -> Uuid {
    Uuid::from_u128(id.as_u128().saturating_add(1))
}

/// 7: a `tenant` grant means "everyone here" only when it names this tenant.
#[tokio::test]
async fn a_tenant_grant_counts_only_for_its_own_tenant() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let other = new_tenant(&f.pool, "elsewhere").await?;
    let with_role = f.member("with-role", &["*"]).await?;
    // Without a role, projects, knowledge bases and MCP servers go by grants alone.
    let plain = new_user(&f.pool, "plain").await?;
    add_membership(&f.pool, f.tenant, plain, "member").await?;
    let plain = Member {
        id: plain,
        token: token(&f.pool, f.tenant, plain).await?,
    };
    let mut granted: Vec<(&str, &str, Uuid, Uuid)> = Vec::new();
    for (kind, list, single) in [
        ("agent", "/v1/agents", "/v1/agents/"),
        ("project", "/v1/projects", "/v1/projects/"),
        ("kb", "/v1/kb", "/v1/kb/"),
        ("mcp_server", "/v1/mcp/servers", "/v1/mcp/servers/"),
        ("prism", "/v1/prisms", "/v1/prisms/"),
    ] {
        let mut made = Vec::new();
        for label in ["Right", "Wrong"] {
            made.push(match kind {
                "agent" => {
                    f.agent(json!({"name": label, "systemPrompt": "Be brief."}))
                        .await?
                }
                "project" => id(&f
                    .call(
                        &f.owner,
                        Method::POST,
                        list,
                        Some(json!({"name": label})),
                        StatusCode::CREATED,
                    )
                    .await?)?,
                "kb" => f.knowledge_base().await?,
                "prism" => f.prism(label).await?,
                _ => f.mcp_server(&f.owner, &label.to_lowercase()).await?,
            });
        }
        let [right, wrong] = made.as_slice() else {
            return Err("two resources expected".into());
        };
        f.plant_grant(kind, *right, ("tenant", f.tenant.as_uuid()))
            .await?;
        f.plant_grant(kind, *wrong, ("tenant", other.as_uuid()))
            .await?;
        granted.push((list, single, *right, *wrong));
    }
    for (list, single, right, wrong) in granted {
        // These two have no read route of their own; the share list asks for the same access.
        let tail = if list.contains("mcp") || list.contains("kb") {
            "/grants"
        } else {
            ""
        };
        let readers = if list.contains("agents") || list.contains("prisms") {
            vec![&with_role]
        } else {
            vec![&with_role, &plain]
        };
        for who in readers {
            let seen = f
                .call(who, Method::GET, list, None, StatusCode::OK)
                .await?
                .to_string();
            assert!(seen.contains(&right.to_string()), "{list}: {seen}");
            assert!(!seen.contains(&wrong.to_string()), "{list}: {seen}");
            for (resource, expected) in [(right, StatusCode::OK), (wrong, StatusCode::NOT_FOUND)] {
                let path = format!("{single}{resource}{tail}");
                f.call(who, Method::GET, &path, None, expected).await?;
            }
        }
        if list.contains("kb") || list.contains("projects") {
            let own = f
                .call(&f.owner, Method::GET, list, None, StatusCode::OK)
                .await?;
            let badge = |resource: Uuid| {
                own.get("data")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|row| row.get("id") == Some(&json!(resource)))
                    .and_then(|row| row.get("visibility"))
                    .and_then(Value::as_str)
            };
            assert_eq!(badge(right), Some("workspace"), "{own}");
            assert_eq!(badge(wrong), Some("private"), "{own}");
        }
        if list.contains("projects") {
            let mut tx = f.pool.begin_tenant(f.tenant, Some(plain.id)).await?;
            for (project, title) in [(right, "RIGHTCARD"), (wrong, "WRONGCARD")] {
                sqlx::query(
                    "INSERT INTO memory_entries \
                       (id, tenant_id, user_id, project_id, section, source, title, summary, content) \
                     VALUES ($1, $2, $3, $4, 'projects', 'manual', $5, $5, $5)",
                )
                .bind(Uuid::now_v7())
                .bind(f.tenant.as_uuid())
                .bind(plain.id.as_uuid())
                .bind(project)
                .bind(title)
                .execute(tx.conn())
                .await?;
            }
            tx.commit().await?;
            let path = "/v1/memories?includeAllProjects=true";
            let cards = f
                .call(&plain, Method::GET, path, None, StatusCode::OK)
                .await?
                .to_string();
            assert!(
                cards.contains("RIGHTCARD") && !cards.contains("WRONGCARD"),
                "{cards}"
            );
        }
        if list.contains("mcp") {
            f.call(
                &f.owner,
                Method::PATCH,
                "/v1/admin/mcp-policy",
                Some(json!({"allowSharedDelegation": true})),
                StatusCode::OK,
            )
            .await?;
            let refused = f.delegated_preview(&plain, right, other).await?;
            assert!(
                refused.contains("mcp_delegation_not_authorized"),
                "{refused}"
            );
            let allowed = f.delegated_preview(&plain, right, f.tenant).await?;
            // Past the delegation check; the fixture's tool has no real schema hash to go further.
            assert!(allowed.contains("schema hash"), "{allowed}");
        }
    }
    Ok(())
}

/// 9: the owner keeps their own admin grant.
#[tokio::test]
async fn the_agent_owners_own_grant_cannot_be_lowered() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let agent = f
        .agent(json!({"name": "Desk", "systemPrompt": "Be brief."}))
        .await?;
    let colleague = f.member("colleague", &["agent.view"]).await?;
    let path = format!("/v1/agents/{agent}/grants");
    let levels = async |who: &Member| -> TestResult<Vec<String>> {
        let body = f
            .call(&f.owner, Method::GET, &path, None, StatusCode::OK)
            .await?;
        Ok(arr(&body, "data")?
            .iter()
            .filter(|row| row.get("principalId") == Some(&json!(who.id.as_uuid())))
            .filter_map(|row| row.get("accessLevel").and_then(Value::as_str))
            .map(str::to_owned)
            .collect())
    };
    for (who, level, expected) in [
        (&f.owner, "admin", StatusCode::OK),
        (&f.owner, "edit", StatusCode::BAD_REQUEST),
        (&f.owner, "view", StatusCode::BAD_REQUEST),
        (&colleague, "admin", StatusCode::OK),
        (&colleague, "view", StatusCode::OK),
    ] {
        f.call(
            &f.owner,
            Method::POST,
            &path,
            Some(json!({
                "principalKind": "user", "principalId": who.id.as_uuid(), "accessLevel": level
            })),
            expected,
        )
        .await?;
    }
    assert_eq!(levels(&f.owner).await?, ["admin"]);
    assert_eq!(levels(&colleague).await?, ["view"]);
    Ok(())
}

// ---------------------------------------------------------------------------
// A model that refuses
// ---------------------------------------------------------------------------

const REFUSAL_TEST: &str = "it_data_exposure::follow_up::a_model_refusal_is_a_withdrawn_answer";
const WIRE_FORMAT: &str = "RANTAI_LLM_API_FORMAT";

/// A Messages endpoint: it refuses any question that says REFUSEME and grades every judge call.
async fn spawn_refusing_llm() -> TestResult<(String, Arc<Mutex<Vec<Value>>>)> {
    let bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = bodies.clone();
    let app = Router::new().route(
        "/v1/messages",
        post(move |axum::Json(body): axum::Json<Value>| {
            let sink = sink.clone();
            async move {
                let judge = body.get("output_config").is_some();
                let last = body
                    .get("messages")
                    .and_then(Value::as_array)
                    .and_then(|list| list.last())
                    .and_then(|message| message.get("content"))
                    .and_then(Value::as_array)
                    .and_then(|blocks| blocks.last())
                    .map(Value::to_string)
                    .unwrap_or_default();
                let (text, stop) = if judge {
                    let met = json!({"index": 1, "met": true, "reason": "ok"});
                    (json!({"criteria": [met]}).to_string(), "end_turn")
                } else if last.contains("REFUSEME") {
                    ("PARTIALTEXT".to_owned(), "refusal")
                } else {
                    ("plain answer".to_owned(), "end_turn")
                };
                if let Ok(mut list) = sink.lock() {
                    list.push(body);
                }
                let frames = [
                    json!({"type": "content_block_delta", "index": 0,
                           "delta": {"type": "text_delta", "text": text}}),
                    json!({"type": "message_delta", "delta": {"stop_reason": stop},
                           "usage": {"output_tokens": 1}}),
                    json!({"type": "message_stop"}),
                ];
                let sse: String = frames.iter().map(|f| format!("data: {f}\n\n")).collect();
                ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("http://{addr}"), bodies))
}

/// 2 and 8: only the Messages protocol reports a refusal, and the server picks the protocol from
/// its environment, so the test runs itself again with that variable set.
#[tokio::test]
async fn a_model_refusal_is_a_withdrawn_answer() -> TestResult {
    if std::env::var(WIRE_FORMAT).as_deref() != Ok("anthropic") {
        let child = tokio::process::Command::new(std::env::current_exe()?)
            .args(["--exact", REFUSAL_TEST, "--nocapture"])
            .env(WIRE_FORMAT, "anthropic")
            .output()
            .await?;
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        assert!(child.status.success(), "{log}");
        assert!(log.contains("1 passed"), "the child ran no test: {log}");
        return Ok(());
    }
    let Some(mut f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base_url, bodies) = spawn_refusing_llm().await?;
    f.state.llm_base_url = Some(Arc::from(base_url.as_str()));
    f.app = build_router_and_openapi(f.state.clone()).0;
    let sent = |judge: bool| -> Vec<String> {
        bodies
            .lock()
            .map(|list| {
                list.iter()
                    .filter(|body| body.get("output_config").is_some() == judge)
                    .map(Value::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };

    let agent = f
        .agent(json!({"name": "Desk", "systemPrompt": "Be brief."}))
        .await?;
    for (name, prompt) in [("a-answered", "halo"), ("b-refused", "REFUSEME please")] {
        f.call(
            &f.owner,
            Method::POST,
            &format!("/v1/agents/{agent}/evals/cases"),
            Some(json!({"name": name, "prompt": prompt, "criteria": ["is polite"]})),
            StatusCode::CREATED,
        )
        .await?;
    }
    let run = f.eval_run(&f.owner, agent).await?;
    assert_eq!(sent(false).len(), 2, "both cases ask the model");
    assert_eq!(at(&run, "/results/0/result")?, "passed", "{run}");
    assert_eq!(at(&run, "/results/1/result")?, "failed", "{run}");
    assert!(
        at(&run, "/results/1/trials/0/failureReasons/0")?
            .to_string()
            .contains("refused"),
        "{run}"
    );
    assert!(!run.to_string().contains("PARTIALTEXT"), "{run}");
    let judged = sent(true);
    assert_eq!(judged.len(), 1, "only the answered case is judged");
    assert!(!judged.join("").contains("REFUSEME"));

    // In chat: not remembered, but still there for the follow-up.
    let chat = f.chat("REFUSEME durian").await?;
    let stream = f.turn(chat, json!({"content": "REFUSEME durian"})).await?;
    assert!(stream.contains("model_refusal"), "{stream}");
    assert_eq!(f.excluded(chat).await?, [true]);
    assert_eq!(f.summary(chat).await?.0, None);
    f.turn(chat, json!({"content": "rambutan then"})).await?;
    assert_eq!(f.excluded(chat).await?, [true, false]);
    assert_eq!(f.summary(chat).await?.0.as_deref(), Some("rambutan then"));
    let last = sent(false)
        .into_iter()
        .rfind(|body| body.contains("rambutan then"))
        .ok_or("the follow-up never reached the model")?;
    assert!(last.contains("REFUSEME durian"), "{last}");
    assert!(!last.contains("PARTIALTEXT"), "{last}");
    Ok(())
}

/// The client names a chat after a question it has yet to send. Stopped in between, the chat keeps
/// the title and never sees the question, so a later turn must not vouch for that title.
#[tokio::test]
async fn a_title_is_findable_only_as_a_kept_question_or_a_name_the_person_gave() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let chat = f.chat("lychee merger").await?;
    f.turn(
        chat,
        json!({"content": "mangosteen harvest for the whole family"}),
    )
    .await?;
    let id = chat.to_string();
    let found = f.search_past_chats("mangosteen").await?;
    assert!(
        found.contains(&id) && !found.contains("lychee"),
        "the chat is found by what was asked, without its title: {found}"
    );
    assert!(
        !f.summary(chat)
            .await?
            .1
            .unwrap_or_default()
            .contains("lychee")
    );
    assert!(!f.search_past_chats("lychee").await?.contains(&id));

    // An index written before titles were checked still holds this one.
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.owner.id)).await?;
    sqlx::query(
        "UPDATE chat_sessions SET summary_tsv = to_tsvector('simple', title || ' ' || summary_text) \
         WHERE id = $1",
    )
    .bind(chat)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    assert!(!f.search_past_chats("merger lychee").await?.contains(&id));
    assert!(f.search_past_chats("family harvest").await?.contains(&id));

    // Control: the same words once the person has chosen them.
    f.call(
        &f.owner,
        Method::PATCH,
        &format!("/v1/chats/{chat}"),
        Some(json!({"title": "lychee merger"})),
        StatusCode::OK,
    )
    .await?;
    let found = f.search_past_chats("lychee merger").await?;
    assert!(found.contains(&id), "{found}");

    // Control: titles as the web client makes them, from a long question and from a file.
    let shortened = f.chat("papaya in the second…").await?;
    f.turn(
        shortened,
        json!({"content": "\npapaya in the second half of the year"}),
    )
    .await?;
    let found = f.search_past_chats("papaya").await?;
    assert!(found.contains("papaya in the second…"), "{found}");
    let named_after_file = f.chat("soursop-prices.csv").await?;
    f.turn(named_after_file, json!({"content": "what does this say"}))
        .await?;
    assert!(
        !f.search_past_chats("soursop")
            .await?
            .contains(&named_after_file.to_string())
    );
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.owner.id)).await?;
    sqlx::query(
        "UPDATE chat_messages SET attachments = '[{\"filename\": \"soursop-prices.csv\"}]' \
         WHERE session_id = $1 AND role = 'user'",
    )
    .bind(named_after_file)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let found = f.search_past_chats("soursop").await?;
    assert!(found.contains(&named_after_file.to_string()), "{found}");
    Ok(())
}

/// A card the model saved goes with its answer when the answer is withdrawn.
#[tokio::test]
async fn a_withdrawn_answer_saves_no_memory_card() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    f.set_policy(&blocking_nik()).await?;
    let cards = async || {
        let page = f
            .call(&f.owner, Method::GET, "/v1/memories", None, StatusCode::OK)
            .await?;
        TestResult::Ok(arr(&page, "data")?.len())
    };
    for (reply, withdrawn) in [(leaking_reply(), true), ("plain answer".to_owned(), false)] {
        f.llm.set_reply(&reply);
        f.llm.call_tool_once(
            "memory_save",
            &json!({"section": "topics", "title": "Tea", "content": "Likes tea."}),
        );
        let chat = f.chat("tea").await?;
        let stream = f.turn(chat, json!({"content": "remember tea"})).await?;
        assert!(stream.contains("Memory updated: Tea"), "{stream}");
        assert_eq!(stream.contains("event: retract"), withdrawn, "{stream}");
        assert_eq!(cards().await?, usize::from(!withdrawn));
    }
    Ok(())
}
