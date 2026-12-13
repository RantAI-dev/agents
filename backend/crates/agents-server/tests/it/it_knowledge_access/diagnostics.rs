//! What the service says about itself, and how much is still to be deleted there, are not for
//! everyone who may ask a question.
use super::sync::remote;
use super::*;

const INTERNAL: &str = "http://10.0.0.7:9000 refused key sk-live-1";

/// Known codes with and without internal details, and things nobody here knows.
fn raw_degrades() -> Value {
    json!([
        { "component": "reranker", "reason": "unavailable", "detail": INTERNAL },
        "embedder_unavailable",
        { "component": "ocr", "reason": INTERNAL },
        { "component": INTERNAL, "reason": "unavailable" },
        INTERNAL,
        7
    ])
}

/// The known ones, and one line for all the rest.
fn safe_degrades() -> Value {
    json!([
        { "component": "reranker", "reason": "unavailable" },
        "embedder_unavailable",
        { "component": "rantai_kb", "reason": "degraded" }
    ])
}

#[tokio::test]
async fn only_known_codes_of_the_service_are_passed_on() -> TestResult {
    let (model, upstream) = (Model::spawn().await?, Upstream::spawn().await?);
    let Some(f) = Fx::with(Backends {
        model: Some(&model),
        upstream: Some(&upstream),
    })
    .await?
    else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let doc = id(&f.doc(kb, "One", "First text.", &[]).await?)?;
    upstream.set(|state| {
        state.search = json!({ "chunks": [], "degrades": raw_degrades() });
        state.degrades = Some(raw_degrades());
    })?;
    let body = json!({ "query": "terms", "kbIds": [kb] });
    let found = f
        .ok(&f.owner, Method::POST, "/v1/kb/search", Some(body))
        .await?;
    assert_eq!(at(&found, "/degrades")?, &safe_degrades());
    let read = f
        .get(&f.owner, &format!("/v1/kb/{kb}/documents/{doc}/content"))
        .await?;
    assert_eq!(text_at(&read, "/text")?, "upstream text");
    assert_eq!(at(&read, "/degrades")?, &safe_degrades());

    model.play(
        vec![
            calls("search", "kb_search", &json!({ "query": "terms" })),
            calls("read", "kb_read", &json!({ "documentId": doc })),
            says("Read it."),
        ],
        &[],
    )?;
    let chat = f.chat(&f.owner, json!({ "title": "Turn" })).await?;
    let question = json!({ "content": "Anything new?", "kbIds": [kb] });
    f.ask(&f.owner, chat, question).await?;
    for tool in ["search", "read"] {
        let given: Value = serde_json::from_str(&model.tool_result(tool)?)?;
        assert_eq!(at(&given, "/degrades")?, &safe_degrades(), "{tool}");
    }
    Ok(())
}

#[tokio::test]
async fn how_much_waits_to_be_deleted_is_told_to_who_manages_the_base() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let acl = [f.owner.principal()];
    let hidden = id(&f.doc(kb, "Hidden", "Hidden text.", &acl).await?)?;
    upstream.set(|state| state.fail = vec![("DELETE".to_owned(), 500)])?;
    let path = format!("/v1/kb/{kb}/documents/{hidden}");
    f.ok(&f.owner, Method::DELETE, &path, None).await?;

    let diagnostics = format!("/v1/kb/{kb}/diagnostics");
    let reconcile = format!("/v1/kb/{kb}/reconcile");
    let waiting = async || -> TestResult<Value> {
        let shown = f.get(&f.member, &diagnostics).await?;
        Ok(at(&shown, "/pendingOutboxDeletions")?.clone())
    };
    let nothing = json!({ "processed": 0, "succeeded": 0, "remaining": 0 });
    f.share(kb, &f.member, "view").await?;
    assert_eq!(waiting().await?, json!(0));
    f.share(kb, &f.member, "edit").await?;
    assert_eq!(waiting().await?, json!(0));
    let report = f.ok(&f.member, Method::POST, &reconcile, None).await?;
    assert_eq!(report, nothing);
    f.share(kb, &f.member, "admin").await?;
    assert_eq!(waiting().await?, json!(1));
    let report = f.ok(&f.member, Method::POST, &reconcile, None).await?;
    assert_eq!(
        report,
        json!({ "processed": 1, "succeeded": 0, "remaining": 1 })
    );

    // An editor is not told what their request did, and it does it.
    f.share(kb, &f.member, "edit").await?;
    upstream.set(|state| state.fail.clear())?;
    let report = f.ok(&f.member, Method::POST, &reconcile, None).await?;
    assert_eq!(report, nothing);
    assert!(f.pending().await?.is_empty());
    let shown = f.get(&f.owner, &diagnostics).await?;
    assert_eq!(at(&shown, "/pendingOutboxDeletions")?, &json!(0));
    Ok(())
}
