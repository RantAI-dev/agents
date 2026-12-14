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

/// Puts `INTERNAL` where the service has a word of its own, next to what is ours to show.
fn raw_answers() -> Vec<(&'static str, Value)> {
    let part = |state: &str| json!({ "state": state, "detail": INTERNAL });
    vec![
        (
            "GET /v1/health",
            json!({
                "ok": true, "version": INTERNAL, "tier": INTERNAL,
                "backends": {
                    "embedder": part("ready"), "ocr": part(INTERNAL), "reranker": part("degraded")
                }
            }),
        ),
        (
            "GET /v1/documents/rkb_doc_1/intelligence",
            json!({
                "entities": [
                    { "name": "Merapi", "type": "place", "source": INTERNAL },
                    { "name": "Semeru", "type": INTERNAL },
                    INTERNAL
                ],
                "relations": [
                    { "source": "Merapi", "target": "Java", "type": "located_in", "trace": INTERNAL }
                ],
                "model": INTERNAL
            }),
        ),
        (
            "GET /v1/documents/rkb_doc_1/structure",
            json!({
                "documentId": "rkb_doc_1", "title": "One", "outlineVersion": 2,
                "sections": [{ "id": "s1", "title": "Hills" }],
                "figures": [{
                    "key": "fig-1", "assetKey": INTERNAL, "page": 2, "caption": "A hill.",
                    "kind": INTERNAL
                }],
                "pages": [{ "page": 1, "chars": 12, "path": INTERNAL }, INTERNAL]
            }),
        ),
        (
            "GET /v1/tables",
            json!({ "tables": [{
                "id": "t1", "documentId": "rkb_doc_1", "title": "Heights", "header": ["hill", "m"],
                "manifest": {
                    "columns": ["hill", { "name": "m", "type": "integer", "path": INTERNAL },
                                { "column": "note", "dtype": INTERNAL }],
                    "rowCount": 3, "storage": INTERNAL
                }
            }] }),
        ),
    ]
}

#[tokio::test]
async fn no_text_the_service_wrote_about_itself_reaches_a_reader() -> TestResult {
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
    let confidence = |band: &str, kind: &str| json!({ "topScore": 0.5, "scoreKind": kind, "margin": 0.1, "band": band, "calibrated": true });
    upstream.set(|state| {
        for (call, answer) in raw_answers() {
            state.answers.insert(call.to_owned(), answer);
        }
        state.search = json!({ "chunks": [], "confidence": confidence(INTERNAL, INTERNAL) });
    })?;

    let shown = f.get(&f.owner, "/v1/kb/capabilities").await?;
    assert!(!shown.to_string().contains("10.0.0.7"), "{shown}");
    for (pointer, expected) in [
        ("/version", "unknown"),
        ("/tier", "unknown"),
        ("/backends/embedder/state", "ready"),
        ("/backends/ocr/state", "unknown"),
        ("/backends/reranker/state", "degraded"),
    ] {
        assert_eq!(text_at(&shown, pointer)?, expected, "{pointer}");
    }

    let search = async || {
        let body = json!({ "query": "terms", "kbIds": [kb] });
        let path = "/v1/kb/search";
        f.ok(&f.owner, Method::POST, path, Some(body)).await
    };
    let found = search().await?;
    assert!(!found.to_string().contains("10.0.0.7"), "{found}");
    assert_eq!(text_at(&found, "/confidence/band")?, "unknown");
    assert_eq!(at(&found, "/confidence/scoreKind")?, &Value::Null);
    assert_eq!(at(&found, "/confidence/topScore")?, &json!(0.5));
    for band in ["high", "medium", "med", "low", "none", "no_answer"] {
        let known = json!({ "chunks": [], "confidence": confidence(band, "cosine") });
        upstream.set(|state| state.search = known)?;
        let found = search().await?;
        assert_eq!(text_at(&found, "/confidence/band")?, band);
        assert_eq!(text_at(&found, "/confidence/scoreKind")?, "cosine");
    }

    let read = async |what: &str| {
        let path = format!("/v1/kb/{kb}/documents/{doc}/{what}");
        f.get(&f.owner, &path).await
    };
    assert_eq!(
        read("intelligence").await?,
        json!({
            "entities": [{ "name": "Merapi", "type": "place" }, { "name": "Semeru", "type": null }],
            "relations": [{ "source": "Merapi", "target": "Java", "type": "located_in" }]
        })
    );
    let structure = read("structure").await?;
    let tables = read("tables").await?;
    model.play(
        vec![
            calls("outline", "kb_outline", &json!({ "documentId": doc })),
            says("Read it."),
        ],
        &[],
    )?;
    let chat = f.chat(&f.owner, json!({ "title": "Turn" })).await?;
    let question = json!({ "content": "Anything new?", "kbIds": [kb] });
    f.ask(&f.owner, chat, question).await?;
    let given: Value = serde_json::from_str(&model.tool_result("outline")?)?;
    assert_eq!(at(&given, "/structure")?, &structure);
    assert_eq!(at(&given, "/tables")?, at(&tables, "/tables")?);

    assert_eq!(text_at(&structure, "/sections/0/title")?, "Hills");
    assert_eq!(
        at(&structure, "/figures")?,
        &json!([{ "key": "fig-1", "assetKey": null, "page": 3, "caption": "A hill.", "kind": null }])
    );
    assert_eq!(
        at(&structure, "/pages")?,
        &json!([{ "page": 1, "chars": 12 }])
    );
    assert_eq!(
        at(&tables, "/tables/0/manifest")?,
        &json!({
            "columns": ["hill", { "name": "m", "type": "integer" }, { "name": "note", "type": null }],
            "rowCount": 3
        })
    );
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
