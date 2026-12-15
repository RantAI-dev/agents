//! Saved Prism sources keep their real values behind turn-scoped placeholders.
use super::*;

const PRISM_EMAIL: &str = "budi.santoso@example.co.id";

impl Fixture {
    async fn prism_with_body(&self, title: &str, body: &str) -> TestResult<Uuid> {
        let created = self
            .call(
                &self.owner,
                Method::POST,
                "/v1/prisms",
                Some(json!({
                    "kind": "html", "title": title, "entryFile": "index.html",
                    "bodyContent": body,
                    "files": [{
                        "path": "index.html", "contentType": "text/html",
                        "sizeBytes": body.len(),
                        "sha256Hex": agents_mcp::jcs::sha256_hex(body),
                    }],
                })),
                StatusCode::OK,
            )
            .await?;
        id(&created)
    }

    async fn bind_prism(&self, chat: Uuid, slug: &str, prism: Uuid, body: &str) -> TestResult<()> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner.id))
            .await?;
        sqlx::query(
            "INSERT INTO chat_prism_bindings \
               (tenant_id, chat_id, slug, prism_id, kind, latest_version, latest_sha256) \
             VALUES ($1, $2, $3, $4, 'html', 1, $5)",
        )
        .bind(self.tenant.as_uuid())
        .bind(chat)
        .bind(slug)
        .bind(prism)
        .bind(agents_mcp::jcs::sha256_hex(body))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn stored_messages(&self, chat: Uuid) -> TestResult<Vec<(String, String)>> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner.id))
            .await?;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT role, content #>> '{}'::text[] FROM chat_messages \
             WHERE session_id = $1 ORDER BY seq",
        )
        .bind(chat)
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    async fn prism_versions(&self, prism: Uuid) -> TestResult<Vec<(i64, String)>> {
        let detail = self
            .call(
                &self.owner,
                Method::GET,
                &format!("/v1/prisms/{prism}"),
                None,
                StatusCode::OK,
            )
            .await?;
        Ok(arr(&detail, "versions")?
            .iter()
            .map(|version| {
                (
                    version
                        .get("version")
                        .and_then(Value::as_i64)
                        .unwrap_or_default(),
                    version
                        .get("bodyContent")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                )
            })
            .collect())
    }
}

fn source_with_pii() -> String {
    format!("<p>Email: {PRISM_EMAIL}</p><p>Key: {SECRET}</p>")
}

fn assert_placeholders_only(body: &str) {
    assert!(body.contains("[EMAIL_1]"), "{body}");
    assert!(body.contains("[SECRET_2]"), "{body}");
    assert!(!body.contains(PRISM_EMAIL), "{body}");
    assert!(!body.contains(SECRET), "{body}");
}

#[tokio::test]
async fn every_prism_prompt_path_sends_placeholders_and_never_the_raw_values() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let source = source_with_pii();
    let prism = f.prism_with_body("Doc", &source).await?;

    // Ordinary follow-up on a chat bound to the Prism.
    let follow_chat = f.chat("follow-up").await?;
    f.bind_prism(follow_chat, "doc", prism, &source).await?;
    f.llm.set_reply("plain answer");
    f.llm.clear();
    f.turn(follow_chat, json!({"content": "what does it say?"}))
        .await?;
    let sent = f.llm.sent(is_chat_call);
    assert_eq!(sent.len(), 1);
    assert_placeholders_only(&sent.join(""));

    // Explicit edit of the Prism.
    let edit_chat = f.chat("edit").await?;
    f.llm.clear();
    f.turn(
        edit_chat,
        json!({
            "content": "change the heading",
            "prismIntent": {"edit": {"prismId": prism, "version": 1}}
        }),
    )
    .await?;
    let sent = f.llm.sent(is_chat_call);
    assert_eq!(sent.len(), 1);
    assert_placeholders_only(&sent.join(""));

    // Prism attached to a fresh chat.
    let attached_chat = f.chat("attached").await?;
    f.llm.clear();
    f.turn(
        attached_chat,
        json!({"content": "read this", "prismIds": [prism]}),
    )
    .await?;
    let sent = f.llm.sent(is_chat_call);
    assert_eq!(sent.len(), 1);
    assert_placeholders_only(&sent.join(""));

    // Positive control: a clean Prism source is sent unchanged.
    let clean_source = "<p>Hello clean source 123</p>";
    let clean = f.prism_with_body("Clean", clean_source).await?;
    let clean_chat = f.chat("clean").await?;
    f.llm.clear();
    f.turn(
        clean_chat,
        json!({"content": "read this", "prismIds": [clean]}),
    )
    .await?;
    let sent = f.llm.sent(is_chat_call);
    assert_eq!(sent.len(), 1);
    assert!(sent.join("").contains(clean_source), "{sent:?}");
    Ok(())
}

#[tokio::test]
async fn a_saved_edit_restores_originals_in_the_prism_and_keeps_placeholders_in_chat() -> TestResult
{
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let source = format!("<p>Hubungi {PRISM_EMAIL}</p>");
    let prism = f.prism_with_body("Contact", &source).await?;
    let chat = f.chat("restore").await?;
    f.llm.set_reply(
        "<rantai-artifact id=\"doc\" kind=\"html\" title=\"Contact\">\
         <p>Hubungi [EMAIL_1] sekarang</p></rantai-artifact>",
    );
    f.llm.clear();
    f.turn(
        chat,
        json!({
            "content": "add sekarang",
            "prismIntent": {"edit": {"prismId": prism, "version": 1}}
        }),
    )
    .await?;

    let sent = f.llm.sent(is_chat_call);
    assert_eq!(sent.len(), 1);
    assert!(sent.join("").contains("[EMAIL_1]"), "{sent:?}");
    assert!(!sent.join("").contains(PRISM_EMAIL), "{sent:?}");

    let messages = f.stored_messages(chat).await?;
    let assistant = messages
        .iter()
        .find(|(role, _)| role == "assistant")
        .map(|(_, content)| content.clone())
        .ok_or("assistant message missing")?;
    assert!(assistant.contains("[EMAIL_1]"), "{assistant}");
    assert!(!assistant.contains(PRISM_EMAIL), "{assistant}");

    let versions = f.prism_versions(prism).await?;
    let latest = versions
        .iter()
        .max_by_key(|(version, _)| *version)
        .ok_or("no prism version")?;
    assert_eq!(latest.0, 2);
    assert!(latest.1.contains(PRISM_EMAIL), "{latest:?}");
    assert!(!latest.1.contains("[EMAIL_1]"), "{latest:?}");
    Ok(())
}

#[tokio::test]
async fn refreshed_older_answer_sources_carry_placeholders_not_raw_values() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let source = source_with_pii();
    let prism = f.prism_with_body("Doc", &source).await?;
    let chat = f.chat("older").await?;
    f.bind_prism(chat, "doc", prism, &source).await?;

    let old_answer = "<rantai-artifact id=\"doc\" kind=\"html\" title=\"Doc\">\
                      <p>Old source</p></rantai-artifact>";
    {
        let mut tx = f.pool.begin_tenant(f.tenant, Some(f.owner.id)).await?;
        let message = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO chat_messages \
               (id, tenant_id, session_id, seq, role, content, status) \
             VALUES ($1, $2, $3, 1, 'assistant', to_jsonb($4::text), 'active')",
        )
        .bind(message)
        .bind(f.tenant.as_uuid())
        .bind(chat)
        .bind(old_answer)
        .execute(tx.conn())
        .await?;
        // Only an answer that saved this Prism shows its current source.
        sqlx::query(
            "INSERT INTO chat_prism_occurrences \
               (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256) \
             VALUES ($1, $2, $3, 0, 'doc', $4, 1, 'old')",
        )
        .bind(f.tenant.as_uuid())
        .bind(chat)
        .bind(message.to_string())
        .bind(prism)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    f.llm.set_reply("plain answer");
    f.llm.clear();
    f.turn(chat, json!({"content": "continue"})).await?;

    let bodies = f.llm.sent(is_chat_call);
    assert_eq!(bodies.len(), 1);
    let first = bodies.first().ok_or("chat request missing")?;
    let sent: Value = serde_json::from_str(first)?;
    let history = arr(&sent, "messages")?
        .iter()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("assistant"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .ok_or("assistant history message missing")?
        .to_owned();
    assert!(history.contains("[EMAIL_1]"), "{history}");
    assert!(history.contains("[SECRET_2]"), "{history}");
    assert!(!history.contains(PRISM_EMAIL), "{history}");
    assert!(!history.contains(SECRET), "{history}");
    Ok(())
}
