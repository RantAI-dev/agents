//! A turn reads Knowledge for as long as it runs, so access is asked for at every read; and what
//! `rantai-kb` refuses is not made up for with our own copy.
use super::*;

use agents_server::routes_prisms_billing::run_next_eval_job_in_tenant;

/// What happens to the member's access while the model is thinking.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Between {
    Nothing,
    GrantRevoked,
    UnitLeft,
    DocumentDeleted,
    UnitJoined,
    BaseShared,
}

/// Runs one turn that lists the documents, then reads `doc`, with `between` in the middle. Returns
/// what the read gave the model.
async fn read_after(f: &Fx, model: &Model, between: Between) -> TestResult<String> {
    let kb = f.kb("Turn").await?;
    let late = f.kb("Late").await?;
    let unit = f.unit().await?;
    let text = "Rinjani budget is 420.";
    let acl = match between {
        Between::UnitLeft | Between::UnitJoined => vec![format!("group:{unit}")],
        _ => Vec::new(),
    };
    let home = if between == Between::BaseShared {
        late
    } else {
        kb
    };
    let doc = id(&f.doc(home, "Budget", text, &acl).await?)?;
    f.share(kb, &f.member, "view").await?;
    if between == Between::UnitLeft {
        f.join(unit, &f.member).await?;
    }

    model.play(
        vec![
            calls("list", "kb_list_documents", &json!({})),
            calls("read", "kb_read", &json!({ "documentId": doc })),
            says("Read it."),
        ],
        &[2],
    )?;
    let chat = f.chat(&f.member, json!({ "title": "Turn" })).await?;
    let question = json!({ "content": "Anything new?", "kbIds": [kb, late] });
    let interrupt = async {
        model.held().await?;
        match between {
            Between::Nothing => {}
            Between::GrantRevoked => f.unshare(kb, &f.member).await?,
            Between::UnitLeft => f.leave(unit, &f.member).await?,
            Between::UnitJoined => f.join(unit, &f.member).await?,
            Between::BaseShared => f.share(late, &f.member, "view").await?,
            Between::DocumentDeleted => {
                let path = format!("/v1/kb/{kb}/documents/{doc}");
                f.ok(&f.owner, Method::DELETE, &path, None).await?;
            }
        }
        model.release()?;
        TestResult::Ok(())
    };
    let (stream, interrupted) = tokio::join!(f.ask(&f.member, chat, question), interrupt);
    interrupted?;
    let stream = stream?;
    assert!(stream.contains("Read it."), "{stream}");
    let listed = model.tool_result("list")?;
    let listed_at_first = !matches!(between, Between::UnitJoined | Between::BaseShared);
    assert_eq!(
        listed.contains(&doc.to_string()),
        listed_at_first,
        "{listed}"
    );
    let read = model.tool_result("read")?;
    assert_eq!(stream.contains("Rinjani"), read.contains(text), "{stream}");
    Ok(read)
}

#[tokio::test]
async fn a_running_turn_reads_no_more_once_access_is_gone() -> TestResult {
    let model = Model::spawn().await?;
    let Some(f) = Fx::with(Backends {
        model: Some(&model),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(());
    };
    let kept = read_after(&f, &model, Between::Nothing).await?;
    assert!(kept.contains("Rinjani budget is 420."), "{kept}");
    for between in [
        Between::GrantRevoked,
        Between::UnitLeft,
        Between::DocumentDeleted,
    ] {
        let read = read_after(&f, &model, between).await?;
        assert!(!read.contains("Rinjani"), "{between:?}: {read}");
    }
    Ok(())
}

#[tokio::test]
async fn access_given_during_a_turn_starts_with_the_next_one() -> TestResult {
    let model = Model::spawn().await?;
    let Some(f) = Fx::with(Backends {
        model: Some(&model),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(());
    };
    for between in [Between::UnitJoined, Between::BaseShared] {
        let read = read_after(&f, &model, between).await?;
        assert!(!read.contains("Rinjani"), "{between:?}: {read}");
    }
    Ok(())
}

/// An agent the member made themselves, on a base the owner shared with them.
async fn members_agent(f: &Fx) -> TestResult<(Uuid, Uuid, Uuid)> {
    let kb = f.kb("Panel").await?;
    let doc = id(&f.doc(kb, "Budget", "Rinjani budget is 420.", &[]).await?)?;
    f.share(kb, &f.member, "view").await?;
    let body = json!({
        "name": "Mine", "systemPrompt": "Be brief.", "status": "draft", "kbIds": [kb],
        "memoryEnabled": false
    });
    let agent = id(&f
        .ok(&f.member, Method::POST, "/v1/agents", Some(body))
        .await?)?;
    Ok((agent, kb, doc))
}

#[tokio::test]
async fn chat_and_test_panel_stop_at_a_revocation_and_take_back_their_source() -> TestResult {
    let model = Model::spawn().await?;
    let Some(f) = Fx::with(Backends {
        model: Some(&model),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(());
    };
    f.make_member_a_builder().await?;
    for (panel, revoked) in [(false, false), (false, true), (true, false), (true, true)] {
        let (agent, kb, doc) = members_agent(&f).await?;
        let (path, body) = if panel {
            let body = json!({ "content": "Anything new?" });
            (format!("/v1/agents/{agent}/test"), body)
        } else {
            let chat = f.chat(&f.member, json!({ "title": "Turn" })).await?;
            let body = json!({ "content": "Anything new?", "kbIds": [kb] });
            (format!("/v1/chats/{chat}/messages"), body)
        };
        model.play(
            vec![
                calls("read", "kb_read", &json!({ "documentId": doc })),
                calls("again", "kb_read", &json!({ "documentId": doc })),
                says("Read it."),
            ],
            &[2],
        )?;
        let ask = async {
            let res = call(&f.app, Method::POST, &path, &f.member.token, Some(body)).await?;
            assert_eq!(res.status(), StatusCode::OK);
            tokio::time::timeout(LONG, body_text(res)).await?
        };
        let interrupt = async {
            model.held().await?;
            if revoked {
                f.unshare(kb, &f.member).await?;
            }
            model.release()?;
            TestResult::Ok(())
        };
        let (stream, interrupted) = tokio::join!(ask, interrupt);
        interrupted?;
        let stream = stream?;
        assert!(model.tool_result("read")?.contains("Rinjani"));
        assert_eq!(model.tool_result("again")?.contains("Rinjani"), !revoked);
        // The first read cited its source before the revocation.
        assert!(stream.contains("event: citations"), "{stream}");
        assert_eq!(stream.contains("Rinjani"), !revoked, "{stream}");
    }
    Ok(())
}

#[tokio::test]
async fn an_evaluation_searches_with_the_access_of_the_moment() -> TestResult {
    let model = Model::spawn().await?;
    let Some(f) = Fx::with(Backends {
        model: Some(&model),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(());
    };
    f.make_member_a_builder().await?;
    for revoked in [false, true] {
        let (agent, kb, _) = members_agent(&f).await?;
        f.ok(
            &f.member,
            Method::POST,
            &format!("/v1/agents/{agent}/evals/cases"),
            Some(json!({ "name": "Budget", "prompt": "Rinjani", "expectedContains": ["420"] })),
        )
        .await?;
        // Four trials run at a time, so the fifth starts when one of those is answered.
        model.play(vec![says("420"); 5], &[1, 2, 3, 4])?;
        f.ok(
            &f.member,
            Method::POST,
            &format!("/v1/agents/{agent}/evals/run"),
            Some(json!({ "trials": 5 })),
        )
        .await?;
        let run = async {
            let job = run_next_eval_job_in_tenant(&f.state, Some(f.tenant));
            assert!(tokio::time::timeout(LONG, job).await??);
            TestResult::Ok(())
        };
        let interrupt = async {
            model.held().await?;
            if revoked {
                f.unshare(kb, &f.member).await?;
            }
            model.release()?;
            TestResult::Ok(())
        };
        let (ran, interrupted) = tokio::join!(run, interrupt);
        interrupted?;
        ran?;
        let grounded: Vec<bool> = model
            .requests()?
            .iter()
            .map(|request| request.to_string().contains("budget is 420"))
            .collect();
        assert_eq!(grounded, [true, true, true, true, !revoked]);
    }
    Ok(())
}

/// The documents upstream knows, each with a chunk, a table and a place in a version warning.
fn upstream_finds(documents: &[&str]) -> Value {
    let each = |make: &dyn Fn(&str) -> Value| documents.iter().map(|id| make(id)).collect();
    let chunks: Vec<Value> = each(&|id| {
        json!({ "id": id, "documentId": id, "documentTitle": "t", "content": format!("text of {id}"),
                "page": 1, "similarity": 0.9 })
    });
    let tables: Vec<Value> =
        each(&|id| json!({ "documentId": id, "tableId": format!("tbl_{id}"), "title": id }));
    json!({
        "chunks": chunks, "tables": tables, "degrades": [],
        "multiVersionWarning": [{
            "docKey": "plan", "documentIds": documents,
            "versions": documents.iter().map(|id| format!("v-{id}")).collect::<Vec<_>>()
        }]
    })
}

#[tokio::test]
async fn an_upstream_refusal_is_not_answered_from_our_own_copy() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = Fx::with(Backends {
        upstream: Some(&upstream),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let doc = f
        .doc(kb, "Budget", "Semeru budget is 99 locally.", &[])
        .await?;
    let remote = text_at(&doc, "/externalDocId")?.to_owned();
    // Our copy can be searched once the document is ready, which following its job makes it.
    let job = format!("/v1/kb/{kb}/jobs/{}", text_at(&doc, "/ingestJobId")?);
    f.get(&f.owner, &job).await?;
    upstream.set(|state| state.search = upstream_finds(&[&remote]))?;
    let body = json!({ "query": "Semeru", "kbIds": [kb] });
    let search = async |refuse: Option<u16>| -> TestResult<Value> {
        upstream.set(|state| state.refuse = refuse)?;
        upstream.calls()?;
        let found = f
            .ok(&f.owner, Method::POST, "/v1/kb/search", Some(body.clone()))
            .await?;
        assert_eq!(upstream.calls()?, ["POST /v1/search"]);
        Ok(found)
    };

    let found = search(None).await?;
    assert_eq!(
        text_at(&found, "/hits/0/snippet")?,
        format!("text of {remote}")
    );
    for refused in [400, 401, 403, 404] {
        let found = search(Some(refused)).await?;
        assert_eq!(at(&found, "/hits")?, &json!([]), "{refused}: {found}");
        assert!(!found.to_string().contains("locally"), "{refused}: {found}");
        assert_eq!(arr(&found, "degrades")?.len(), 1, "{refused}: {found}");
    }
    for away in [429, 500, 503] {
        let found = search(Some(away)).await?;
        assert!(
            text_at(&found, "/hits/0/snippet")?.contains("locally"),
            "{away}: {found}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn upstream_tables_and_version_warnings_obey_the_document_acl() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = Fx::with(Backends {
        upstream: Some(&upstream),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    f.share(kb, &f.member, "view").await?;
    let only_owner = [f.owner.principal()];
    let open = f.doc(kb, "Open", "Open text.", &[]).await?;
    let hidden = f.doc(kb, "Hidden", "Hidden text.", &only_owner).await?;
    let (open, hidden) = (
        text_at(&open, "/externalDocId")?.to_owned(),
        text_at(&hidden, "/externalDocId")?.to_owned(),
    );
    upstream.set(|state| state.search = upstream_finds(&[&open, &hidden]))?;
    let body = json!({ "query": "plan", "kbIds": [kb] });
    let search = async |who: &Person| {
        f.ok(who, Method::POST, "/v1/kb/search", Some(body.clone()))
            .await
    };

    let all = search(&f.owner).await?;
    for list in ["hits", "tables"] {
        assert_eq!(arr(&all, list)?.len(), 2, "{all}");
    }
    assert_eq!(
        at(&all, "/multiVersionWarning/0/documentIds")?,
        &json!([open, hidden])
    );

    let some = search(&f.member).await?;
    assert_eq!(arr(&some, "hits")?.len(), 1, "{some}");
    assert_eq!(text_at(&some, "/tables/0/documentId")?, open);
    assert!(!some.to_string().contains(&hidden), "{some}");
    assert_eq!(at(&some, "/multiVersionWarning")?, &json!([]));
    Ok(())
}

#[tokio::test]
async fn the_reading_tools_share_the_rule_for_an_upstream_that_refuses() -> TestResult {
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
    let text = "# Semeru heading\n\nSemeru budget is 99 locally.";
    let doc = id(&f.doc(kb, "Budget", text, &[]).await?)?;
    upstream.set(|state| state.search = upstream_finds(&[]))?;
    for (refuse, local) in [(403, false), (404, false), (503, true)] {
        upstream.set(|state| state.refuse = Some(refuse))?;
        model.play(
            vec![
                calls("read", "kb_read", &json!({ "documentId": doc })),
                calls("outline", "kb_outline", &json!({ "documentId": doc })),
                says("Read it."),
            ],
            &[],
        )?;
        let chat = f.chat(&f.owner, json!({ "title": "Turn" })).await?;
        let question = json!({ "content": "Anything new?", "kbIds": [kb] });
        f.ask(&f.owner, chat, question).await?;
        for tool in ["read", "outline"] {
            let given = model.tool_result(tool)?;
            assert_eq!(given.contains("Semeru"), local, "{refuse} {tool}: {given}");
        }
    }
    Ok(())
}
