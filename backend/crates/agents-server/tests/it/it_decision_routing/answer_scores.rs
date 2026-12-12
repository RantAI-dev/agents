//! Scoring an answer, and the counts an agent's editors read. Every refusal sits next to the same
//! call succeeding for the person or the answer it is meant for.
use super::*;

struct Setup {
    stub: Stub,
    fixture: Fixture,
    owner: Member,
    app: Router,
    desk: Uuid,
}

async fn setup() -> TestResult<Option<Setup>> {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(None);
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url).await?;
    let owner = fixture.member("owner").await?;
    let app = app_for(&fixture, &stub);
    let desk = create_agent(
        &app,
        &owner.token,
        json!({"name": "Leave desk", "systemPrompt": "You are the leave desk."}),
    )
    .await?
    .id;
    Ok(Some(Setup {
        stub,
        fixture,
        owner,
        app,
        desk,
    }))
}

impl Setup {
    /// A chat with one answered question; the chat, then the stored question and answer.
    async fn answered(&self, token: &str, chat: Value) -> TestResult<(Uuid, Value, Value)> {
        let chat = create_chat(&self.app, token, chat).await?.id;
        post_message(&self.app, token, chat, json!({"content": "halo"})).await?;
        let messages = self.messages(token, chat).await?;
        let [question, answer] = messages.as_slice() else {
            return Err(format!("expected a question and an answer: {messages:?}").into());
        };
        Ok((chat, question.clone(), answer.clone()))
    }

    async fn messages(&self, token: &str, chat: Uuid) -> TestResult<Vec<Value>> {
        let (status, body) = self
            .call(Method::GET, &format!("/v1/chats/{chat}"), token, None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        Ok(field(&body, "messages")
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> TestResult<(StatusCode, Value)> {
        let req = match body {
            Some(body) => request_json(method, path, token, body)?,
            None => request(method, path, token)?,
        };
        let res = self.app.clone().oneshot(req).await?;
        let status = res.status();
        let text = body_text(res).await?;
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
    }

    async fn score(
        &self,
        token: &str,
        chat: Uuid,
        message: &Value,
        body: Value,
    ) -> TestResult<StatusCode> {
        let path = score_path(chat, message);
        Ok(self.call(Method::PUT, &path, token, Some(body)).await?.0)
    }

    async fn feedback(&self, token: &str) -> TestResult<(StatusCode, Value)> {
        self.feedback_of(self.desk, token).await
    }

    async fn feedback_of(&self, agent: Uuid, token: &str) -> TestResult<(StatusCode, Value)> {
        let path = format!("/v1/agents/{agent}/feedback");
        self.call(Method::GET, &path, token, None).await
    }
}

/// A field of a response body, or `Null`.
fn field(value: &Value, name: &str) -> Value {
    value.get(name).cloned().unwrap_or(Value::Null)
}

fn at(messages: &[Value], index: usize, pointer: &str) -> Value {
    messages
        .get(index)
        .and_then(|message| message.pointer(pointer))
        .cloned()
        .unwrap_or(Value::Null)
}

fn score_path(chat: Uuid, message: &Value) -> String {
    let id = field(message, "id");
    let id = id.as_str().unwrap_or_default();
    format!("/v1/chats/{chat}/messages/{id}/score")
}

#[tokio::test]
async fn a_score_can_be_given_changed_and_taken_back_and_counts_per_version() -> TestResult {
    let Some(s) = setup().await? else {
        return Ok(());
    };
    let token = &s.owner.token;
    let on_desk = json!({"title": "Leave", "agentId": s.desk});
    let (chat, _, answer) = s.answered(token, on_desk.clone()).await?;
    assert_eq!(field(&answer, "canScore"), json!(true), "{answer}");
    assert_eq!(field(&answer, "score"), Value::Null);

    let given = s
        .score(token, chat, &answer, json!({"helpful": true}))
        .await?;
    assert_eq!(given, StatusCode::NO_CONTENT);
    // Two at once still leave one score.
    let worse = json!({"helpful": false, "reason": "wrong_language"});
    let (first, second) = tokio::join!(
        s.score(token, chat, &answer, worse.clone()),
        s.score(token, chat, &answer, worse.clone()),
    );
    assert_eq!(
        (first?, second?),
        (StatusCode::NO_CONTENT, StatusCode::NO_CONTENT)
    );
    let stored = s.messages(token, chat).await?;
    assert_eq!(at(&stored, 1, "/score"), worse);

    let published = s
        .call(
            Method::PATCH,
            &format!("/v1/agents/{}", s.desk),
            token,
            Some(json!({"systemPrompt": "You are the new leave desk.", "publish": true})),
        )
        .await?;
    assert_eq!(published.0, StatusCode::OK);
    let (next_chat, _, next_answer) = s.answered(token, on_desk).await?;
    let given = s
        .score(token, next_chat, &next_answer, json!({"helpful": true}))
        .await?;
    assert_eq!(given, StatusCode::NO_CONTENT);

    let (status, feedback) = s.feedback(token).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        feedback,
        json!({
            "days": 30,
            "helpful": 1,
            "notHelpful": 1,
            "reasons": [{"reason": "wrong_language", "count": 1}],
            "byVersion": [
                {"version": 2, "isLive": true, "helpful": 1, "notHelpful": 0},
                {"version": 1, "isLive": false, "helpful": 0, "notHelpful": 1},
            ],
        }),
        "only counts leave the server"
    );

    let path = score_path(chat, &answer);
    for _ in 0..2 {
        let (removed, _) = s.call(Method::DELETE, &path, token, None).await?;
        assert_eq!(removed, StatusCode::NO_CONTENT);
    }
    assert_eq!(
        at(&s.messages(token, chat).await?, 1, "/score"),
        Value::Null
    );
    let (_, after) = s.feedback(token).await?;
    assert_eq!(
        (&field(&after, "helpful"), &field(&after, "notHelpful")),
        (&json!(1), &json!(0))
    );
    Ok(())
}

#[tokio::test]
async fn only_the_reader_scores_and_only_editors_read_the_counts() -> TestResult {
    let Some(s) = setup().await? else {
        return Ok(());
    };
    let token = &s.owner.token;
    let colleague = s.fixture.member("colleague").await?;
    let (chat, _, answer) = s
        .answered(token, json!({"title": "Mine", "agentId": s.desk}))
        .await?;
    let helpful = json!({"helpful": true});
    let own = s.score(token, chat, &answer, helpful.clone()).await?;
    assert_eq!(own, StatusCode::NO_CONTENT);

    // Nobody else can score it, learn that it exists, or take the score away.
    let theirs = s
        .score(&colleague.token, chat, &answer, json!({"helpful": false}))
        .await?;
    assert_eq!(theirs, StatusCode::NOT_FOUND);
    let path = score_path(chat, &answer);
    s.call(Method::DELETE, &path, &colleague.token, None)
        .await?;
    assert_eq!(
        at(&s.messages(token, chat).await?, 1, "/score/helpful"),
        json!(true)
    );

    // Being allowed to chat with the agent is not enough to read how it is doing; editing it is.
    for (level, expected) in [
        (None, StatusCode::NOT_FOUND),
        (Some("view"), StatusCode::NOT_FOUND),
        (Some("edit"), StatusCode::OK),
    ] {
        if let Some(level) = level {
            let grant = json!({
                "principalKind": "user",
                "principalId": colleague.user_id.as_uuid(),
                "accessLevel": level,
            });
            let path = format!("/v1/agents/{}/grants", s.desk);
            let (granted, body) = s.call(Method::POST, &path, token, Some(grant)).await?;
            assert!(granted.is_success(), "sharing as {level} failed: {body}");
        }
        let (status, body) = s.feedback(&colleague.token).await?;
        assert_eq!(status, expected, "with {level:?}: {body}");
        if expected == StatusCode::OK {
            assert_eq!(field(&body, "helpful"), json!(1));
        }
    }

    // The table keeps workspaces apart, whatever a query forgets to filter on.
    let elsewhere = TenantId::new();
    for (tenant, rows) in [(s.fixture.tenant, 1_i64), (elsewhere, 0)] {
        let mut tx = s.fixture.pool.begin_tenant(tenant, None).await?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM answer_scores WHERE agent_id = $1")
                .bind(s.desk)
                .fetch_one(tx.conn())
                .await?;
        assert_eq!(count, rows);
    }
    Ok(())
}

#[tokio::test]
async fn what_is_not_a_finished_kept_answer_cannot_be_scored() -> TestResult {
    let Some(s) = setup().await? else {
        return Ok(());
    };
    let token = &s.owner.token;
    let helpful = json!({"helpful": true});
    let (chat, question, answer) = s
        .answered(token, json!({"title": "Kept", "agentId": s.desk}))
        .await?;
    let kept = s.score(token, chat, &answer, helpful.clone()).await?;
    assert_eq!(kept, StatusCode::NO_CONTENT, "the control");
    assert_eq!(field(&question, "canScore"), json!(false));
    let asked = s.score(token, chat, &question, helpful.clone()).await?;
    assert_eq!(asked, StatusCode::NOT_FOUND, "a question");
    let (other_chat, _, _) = s
        .answered(token, json!({"title": "Other", "agentId": s.desk}))
        .await?;
    let misplaced = s.score(token, other_chat, &answer, helpful.clone()).await?;
    assert_eq!(
        misplaced,
        StatusCode::NOT_FOUND,
        "an answer of another chat"
    );
    let contradictory = json!({"helpful": true, "reason": "too_long"});
    let refused = s.score(token, chat, &answer, contradictory).await?;
    assert_eq!(refused, StatusCode::BAD_REQUEST);

    let (private, _, unsaved) = s
        .answered(token, json!({"agentId": s.desk, "isIncognito": true}))
        .await?;
    assert_eq!(field(&unsaved, "canScore"), json!(false));
    let incognito = s.score(token, private, &unsaved, helpful.clone()).await?;
    assert_eq!(incognito, StatusCode::NOT_FOUND, "Incognito");

    let mut policy = AiPolicy::default();
    policy.topics.mode = GuardMode::Enforce;
    policy.topics.deny_topics = vec![DenyTopic {
        id: "competitor_pricing".to_owned(),
        description: "Questions about competitors' prices.".to_owned(),
        examples: vec!["berapa harga pesaing?".to_owned()],
    }];
    s.fixture.seed_policy(&policy).await?;
    s.stub
        .enqueue_decision(&blocking("deny_topic:competitor_pricing"), 0);
    let (refused_chat, _, withheld) = s
        .answered(token, json!({"title": "Refused", "agentId": s.desk}))
        .await?;
    assert_eq!(field(&withheld, "status"), json!("retracted"), "{withheld}");
    assert_eq!(field(&withheld, "canScore"), json!(false));
    let withdrawn = s.score(token, refused_chat, &withheld, helpful).await?;
    assert_eq!(withdrawn, StatusCode::NOT_FOUND, "a withheld answer");

    let days = |days: i32| format!("/v1/agents/{}/feedback?days={days}", s.desk);
    for (path, expected) in [
        (days(1), StatusCode::OK),
        (days(0), StatusCode::BAD_REQUEST),
        (days(366), StatusCode::BAD_REQUEST),
    ] {
        let (status, _) = s.call(Method::GET, &path, token, None).await?;
        assert_eq!(status, expected, "{path}");
    }
    Ok(())
}

/// The chat's own agent answers even when a message names another one, so it gets the credit, on
/// the version that answered.
#[tokio::test]
async fn a_score_goes_to_the_agent_and_version_that_answered() -> TestResult {
    let Some(s) = setup().await? else {
        return Ok(());
    };
    let token = &s.owner.token;
    let other = json!({"name": "Other desk", "systemPrompt": "You are the other desk."});
    let other = create_agent(&s.app, token, other).await?.id;
    let chat = json!({"title": "Leave", "agentId": s.desk});
    let chat = create_chat(&s.app, token, chat).await?.id;
    let file = json!({"filename": "note.txt", "dataBase64": "aGFsbw=="});
    let (uploaded, file) = s.call(Method::POST, "/v1/files", token, Some(file)).await?;
    assert_eq!(uploaded, StatusCode::CREATED, "{file}");
    for body in [
        json!({"content": "halo", "agentId": other}),
        json!({"content": "", "attachmentIds": [field(&file, "id")]}),
    ] {
        let frames = post_message(&s.app, token, chat, body).await?;
        assert!(frames.contains(&s.desk.to_string()), "{frames}");
        assert!(!frames.contains(&other.to_string()), "{frames}");
    }

    let update = json!({"systemPrompt": "You are the new leave desk.", "publish": true});
    let path = format!("/v1/agents/{}", s.desk);
    let (published, _) = s.call(Method::PATCH, &path, token, Some(update)).await?;
    assert_eq!(published, StatusCode::OK);

    let stored = s.messages(token, chat).await?;
    assert_eq!(stored.len(), 4, "{stored:?}");
    for answer in stored
        .iter()
        .filter(|m| field(m, "role") == json!("assistant"))
    {
        assert_eq!(field(answer, "routedAgentId"), json!(s.desk), "{answer}");
        assert_eq!(field(answer, "canScore"), json!(true), "{answer}");
        let given = s
            .score(token, chat, answer, json!({"helpful": true}))
            .await?;
        assert_eq!(given, StatusCode::NO_CONTENT);
    }
    let (_, mine) = s.feedback(token).await?;
    assert_eq!(
        field(&mine, "byVersion"),
        json!([{"version": 1, "isLive": false, "helpful": 2, "notHelpful": 0}])
    );
    let (status, theirs) = s.feedback_of(other, token).await?;
    assert_eq!(
        (status, field(&theirs, "helpful")),
        (StatusCode::OK, json!(0))
    );
    Ok(())
}

/// What the table itself refuses, whatever a query forgets.
#[tokio::test]
async fn the_table_refuses_another_workspace_and_a_version_of_another_agent() -> TestResult {
    let Some(s) = setup().await? else {
        return Ok(());
    };
    let token = &s.owner.token;
    let other = json!({"name": "Other desk", "systemPrompt": "You are the other desk."});
    let other = create_agent(&s.app, token, other).await?.id;
    let (chat, _, answer) = s
        .answered(token, json!({"title": "Leave", "agentId": s.desk}))
        .await?;
    let message: Uuid = serde_json::from_value(field(&answer, "id"))?;
    let tenant = s.fixture.tenant;
    let insert = async |scope: TenantId, agent: Uuid| -> TestResult<Option<String>> {
        let mut tx = s.fixture.pool.begin_tenant(scope, None).await?;
        let version: Option<Uuid> =
            sqlx::query_scalar("SELECT published_version_id FROM agents WHERE id = $1")
                .bind(s.desk)
                .fetch_optional(tx.conn())
                .await?
                .flatten();
        let written = sqlx::query(
            "INSERT INTO answer_scores \
                 (tenant_id, message_id, agent_id, agent_version_id, helpful) \
             VALUES ($1, $2, $3, $4, true)",
        )
        .bind(tenant.as_uuid())
        .bind(message)
        .bind(agent)
        .bind(version.unwrap_or_else(Uuid::now_v7))
        .execute(tx.conn())
        .await;
        // Never committed: only whether the row is accepted matters.
        Ok(match written {
            Ok(_) => None,
            Err(error) => Some(
                error
                    .as_database_error()
                    .and_then(|error| error.code())
                    .ok_or("not a database error")?
                    .into_owned(),
            ),
        })
    };
    assert_eq!(insert(tenant, s.desk).await?, None, "the control");
    assert_eq!(
        insert(tenant, other).await?.as_deref(),
        Some("23503"),
        "a version of another agent"
    );
    assert_eq!(
        insert(TenantId::new(), s.desk).await?.as_deref(),
        Some("42501"),
        "another workspace"
    );

    // An answer from before versions were recorded has nothing to count a score under.
    let helpful = json!({"helpful": true});
    let given = s.score(token, chat, &answer, helpful.clone()).await?;
    assert_eq!(given, StatusCode::NO_CONTENT, "the control");
    let mut tx = s
        .fixture
        .pool
        .begin_tenant(tenant, Some(s.owner.user_id))
        .await?;
    sqlx::query("UPDATE chat_messages SET agent_version_id = NULL WHERE id = $1")
        .bind(message)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    let stored = s.messages(token, chat).await?;
    assert_eq!(at(&stored, 1, "/canScore"), json!(false));
    let late = s.score(token, chat, &answer, helpful).await?;
    assert_eq!(late, StatusCode::NOT_FOUND);
    Ok(())
}

/// Another window pins the chat while the router is still deciding: the pinned agent answers, so
/// the frame, the stored answer and the score are all its own.
#[tokio::test]
async fn a_pin_during_routing_is_credited_to_the_agent_that_ran() -> TestResult {
    let Some(s) = setup().await? else {
        return Ok(());
    };
    let token = &s.owner.token;
    let other = json!({"name": "Other desk", "systemPrompt": "You are the other desk."});
    let other = create_agent(&s.app, token, other).await?.id;
    s.stub.enqueue_decision(&allow_naming(other, 0.95), 2_000);
    let auto = json!({"title": "Auto"});
    let chat = create_chat(&s.app, token, auto).await?.id;
    let pin = async {
        while s.stub.decision_requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let path = format!("/v1/chats/{chat}/pin-agent");
        let body = json!({"agentId": s.desk});
        s.call(Method::POST, &path, token, Some(body)).await
    };
    let (frames, pinned) = tokio::join!(
        post_message(
            &s.app,
            token,
            chat,
            json!({"content": "halo", "routing": "auto"})
        ),
        tokio::time::timeout(Duration::from_secs(20), pin),
    );
    assert_eq!(pinned??.0, StatusCode::OK);
    let frames = frames?;
    assert!(frames.contains(&s.desk.to_string()), "{frames}");
    assert!(!frames.contains(&other.to_string()), "{frames}");
    let stored = s.messages(token, chat).await?;
    let answer = stored.get(1).ok_or("no stored answer")?;
    assert_eq!(field(answer, "routedAgentId"), json!(s.desk));
    let given = s
        .score(token, chat, answer, json!({"helpful": true}))
        .await?;
    assert_eq!(given, StatusCode::NO_CONTENT);
    Ok(())
}
