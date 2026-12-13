//! A saved answer keeps its text and its numbering; what it shows of a source depends on whether the
//! reader may read that source now.
use super::*;

/// Three sources one question finds, each lost in its own way.
struct Sources {
    shared: Uuid,
    unit_kb: Uuid,
    unit: Uuid,
    /// The documents, in the order of [`TITLES`].
    docs: Vec<Uuid>,
}

const TITLES: [&str; 3] = ["Grant plan", "Unit plan", "Short plan"];

async fn sources(f: &Fx) -> TestResult<Sources> {
    let (shared, unit_kb) = (f.kb("Shared").await?, f.kb("Unit").await?);
    f.share(shared, &f.member, "view").await?;
    f.share(unit_kb, &f.member, "view").await?;
    let unit = f.unit().await?;
    f.join(unit, &f.member).await?;
    let acl = [format!("group:{unit}")];
    let mut docs = Vec::new();
    for (kb, title, acl) in [
        (shared, "Grant plan", &[][..]),
        (unit_kb, "Unit plan", &acl[..]),
        (unit_kb, "Short plan", &[][..]),
    ] {
        let text = format!("Krakatau budget of the {title}.");
        docs.push(id(&f.doc(kb, title, &text, acl).await?)?);
    }
    Ok(Sources {
        shared,
        unit_kb,
        unit,
        docs,
    })
}

/// The citations of the answer in `chat`, as the member sees them.
async fn history(f: &Fx, chat: Uuid) -> TestResult<Vec<Value>> {
    let detail = f.get(&f.member, &format!("/v1/chats/{chat}")).await?;
    assert_eq!(text_at(&detail, "/messages/1/role")?, "assistant");
    assert!(
        text_at(&detail, "/messages/1/content")?.contains("Krakatau"),
        "the answer keeps its text: {detail}"
    );
    arr(at(&detail, "/messages/1")?, "citations")
}

fn by_doc(citations: &[Value], doc: Uuid) -> TestResult<&Value> {
    citations
        .iter()
        .find(|cite| cite.get("docId") == Some(&json!(doc)))
        .ok_or_else(|| format!("no citation of {doc} in {citations:?}").into())
}

/// Compares `now` with `before`: the same sources in the same places, with only `lost` withheld.
fn assert_withheld(before: &[Value], now: &[Value], lost: &[Uuid]) -> TestResult {
    assert_eq!(before.len(), now.len());
    for (old, new) in before.iter().zip(now) {
        let doc: Uuid = serde_json::from_value(at(old, "/docId")?.clone())?;
        if !lost.contains(&doc) {
            assert_eq!(old, new, "a source that is still readable stays as it was");
            continue;
        }
        let expected = json!({
            "index": at(old, "/index")?, "page": at(old, "/page")?,
            "kbId": at(old, "/kbId")?, "docId": doc,
            "available": false, "title": "", "filename": "", "snippet": "",
            "score": 0.0, "evidenceId": null
        });
        assert_eq!(*new, expected);
    }
    Ok(())
}

/// Starts as the sources were found: everything readable, with text and a receipt.
fn assert_all_shown(citations: &[Value], sources: &Sources) -> TestResult {
    assert_eq!(citations.len(), sources.docs.len(), "{citations:?}");
    for (doc, title) in sources.docs.iter().zip(TITLES) {
        let cite = by_doc(citations, *doc)?;
        assert_eq!(at(cite, "/available")?, &json!(true));
        assert_eq!(text_at(cite, "/title")?, title);
        assert!(text_at(cite, "/snippet")?.contains("Krakatau"), "{cite}");
        assert!(at(cite, "/evidenceId")?.is_string(), "{cite}");
    }
    Ok(())
}

async fn asked(f: &Fx, sources: &Sources, agent: Option<Uuid>) -> TestResult<(Uuid, Uuid)> {
    let chat = f
        .chat(&f.member, json!({ "title": "Plans", "agentId": agent }))
        .await?;
    let run = Uuid::now_v7();
    let mut body = json!({ "content": "Krakatau", "runId": run });
    if agent.is_none()
        && let Some(fields) = body.as_object_mut()
    {
        fields.insert("kbIds".to_owned(), json!([sources.shared, sources.unit_kb]));
    }
    let stream = f.ask(&f.member, chat, body).await?;
    assert!(stream.contains("Unit plan"), "{stream}");
    Ok((chat, run))
}

#[tokio::test]
async fn history_withholds_each_source_the_reader_lost_and_keeps_the_rest() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let s = sources(&f).await?;
    let (chat, _) = asked(&f, &s, None).await?;
    let before = history(&f, chat).await?;
    assert_all_shown(&before, &s)?;
    let [granted, united, short] = s.docs[..] else {
        return Err("three documents".into());
    };

    f.unshare(s.shared, &f.member).await?;
    assert_withheld(&before, &history(&f, chat).await?, &[granted])?;

    f.leave(s.unit, &f.member).await?;
    assert_withheld(&before, &history(&f, chat).await?, &[granted, united])?;

    let path = format!("/v1/kb/{}/documents/{short}", s.unit_kb);
    f.ok(&f.owner, Method::DELETE, &path, None).await?;
    assert_withheld(
        &before,
        &history(&f, chat).await?,
        &[granted, united, short],
    )?;

    // The row was not touched: access that comes back shows its sources again.
    f.share(s.shared, &f.member, "view").await?;
    f.join(s.unit, &f.member).await?;
    assert_withheld(&before, &history(&f, chat).await?, &[short])
}

#[tokio::test]
async fn an_agents_own_bases_do_not_widen_what_its_citations_show() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let s = sources(&f).await?;
    let private = f.kb("Private").await?;
    f.doc(private, "Private plan", "Krakatau budget, private.", &[])
        .await?;
    let agent = id(&f
        .ok(
            &f.owner,
            Method::POST,
            "/v1/agents",
            Some(json!({
                "name": "Planner", "kbIds": [s.shared, s.unit_kb, private], "citeSources": true
            })),
        )
        .await?)?;
    f.ok(
        &f.owner,
        Method::POST,
        &format!("/v1/agents/{agent}/grants"),
        Some(json!({
            "principalKind": "user", "principalId": f.member.id, "accessLevel": "view"
        })),
    )
    .await?;
    f.make_member_a_builder().await?;
    let (chat, _) = asked(&f, &s, Some(agent)).await?;
    // Retrieval leaves the private base out for this person, and they see all that it did use.
    let before = history(&f, chat).await?;
    assert_all_shown(&before, &s)?;
    f.unshare(s.shared, &f.member).await?;
    assert_withheld(
        &before,
        &history(&f, chat).await?,
        s.docs.get(..1).unwrap_or_default(),
    )
}

#[tokio::test]
async fn a_replayed_run_withholds_a_source_lost_since() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let s = sources(&f).await?;
    let (chat, run) = asked(&f, &s, None).await?;
    let path = format!("/v1/chats/{chat}/runs/{run}/stream");
    let replay = async || -> TestResult<Vec<Value>> {
        let res = call(&f.app, Method::GET, &path, &f.member.token, None).await?;
        assert_eq!(res.status(), StatusCode::OK);
        let text = tokio::time::timeout(LONG, body_text(res)).await??;
        assert!(text.contains("event: done"), "{text}");
        let data = text
            .split("\n\n")
            .find(|frame| frame.contains("event: citations"))
            .and_then(|frame| frame.lines().find_map(|line| line.strip_prefix("data: ")))
            .ok_or("no citations frame")?;
        arr(&serde_json::from_str(data)?, "citations")
    };
    let before = replay().await?;
    assert_all_shown(&before, &s)?;
    f.unshare(s.shared, &f.member).await?;
    assert_withheld(
        &before,
        &replay().await?,
        s.docs.get(..1).unwrap_or_default(),
    )
}

#[tokio::test]
async fn a_stored_pipeline_run_withholds_passages_the_runner_lost() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let s = sources(&f).await?;
    f.make_member_a_builder().await?;
    let pipeline = id(&f
        .ok(
            &f.member,
            Method::POST,
            "/v1/pipelines",
            Some(json!({ "name": "Find", "steps": [{ "name": "find", "toolName": "kb_search" }] })),
        )
        .await?)?;
    let start = json!({ "input": "Krakatau", "idempotencyKey": "find-krakatau-1" });
    let path = format!("/v1/pipelines/{pipeline}/runs");
    let run = f
        .ok(&f.member, Method::POST, &path, Some(start.clone()))
        .await?;
    let output = |run: &Value| -> TestResult<(Vec<Value>, String)> {
        let output = at(run, "/stepStates/0/output")?;
        Ok((
            arr(output, "hits")?,
            text_at(output, "/summary")?.to_owned(),
        ))
    };
    let (before, summary) = output(&run)?;
    assert_all_shown(&before, &s)?;
    assert!(summary.contains("Krakatau"));

    f.unshare(s.shared, &f.member).await?;
    f.unshare(s.unit_kb, &f.member).await?;
    let run_path = format!("/v1/pipeline-runs/{}", id(&run)?);
    let read = f.get(&f.member, &run_path).await?;
    let listed = f.get(&f.member, &path).await?;
    // The same key answers with the stored run.
    let again = f.ok(&f.member, Method::POST, &path, Some(start)).await?;
    assert_eq!(id(&again)?, id(&run)?);
    for run in [&read, at(&listed, "/data/0")?, &again] {
        let (now, summary) = output(run)?;
        assert_withheld(&before, &now, &s.docs)?;
        assert_eq!(summary, "");
    }
    Ok(())
}
