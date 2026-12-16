//! Routes that return, count or change documents answer for what the caller may read now. What is
//! hidden looks like what is missing.
use super::*;

/// A base the member may edit, with one document they can read and one that hides them.
struct Mixed {
    kb: Uuid,
    open: Value,
    hidden: Value,
}

const HIDDEN_TEXT: &str = "Bromo merger terms.";

async fn mixed(f: &Fx) -> TestResult<Mixed> {
    let kb = f.kb("Mixed").await?;
    f.share(kb, &f.member, "edit").await?;
    let open = f.doc(kb, "Open", "Bromo open notes.", &[]).await?;
    let acl = [f.owner.principal()];
    let hidden = f.doc(kb, "Hidden", HIDDEN_TEXT, &acl).await?;
    Ok(Mixed { kb, open, hidden })
}

#[tokio::test]
async fn a_receipt_of_a_deleted_document_is_refused() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let m = mixed(&f).await?;
    let found = f
        .ok(
            &f.owner,
            Method::POST,
            "/v1/kb/search",
            Some(json!({ "query": "Bromo merger", "kbIds": [m.kb] })),
        )
        .await?;
    let doc = id(&m.hidden)?;
    let hits = arr(&found, "hits")?;
    let hit = hits
        .iter()
        .find(|hit| hit.get("docId") == Some(&json!(doc)))
        .ok_or("the document was not found")?;
    let receipt = format!("/v1/evidence/{}", text_at(hit, "/evidenceId")?);
    let missing = format!("/v1/evidence/{}", Uuid::now_v7());

    let detail = f.get(&f.owner, &receipt).await?;
    assert!(text_at(&detail, "/quote")?.contains("merger"), "{detail}");
    assert!(text_at(&detail, "/pageText")?.contains("merger"));
    let get = Method::GET;
    f.hidden(&f.member, get.clone(), &receipt, &missing, None)
        .await?;

    let path = format!("/v1/kb/{}/documents/{doc}", m.kb);
    f.ok(&f.owner, Method::DELETE, &path, None).await?;
    for who in [&f.member, &f.owner] {
        f.hidden(who, get.clone(), &receipt, &missing, None).await?;
    }
    Ok(())
}

#[tokio::test]
async fn an_editor_cannot_delete_or_follow_a_document_that_hides_them() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = Fx::with(Backends {
        upstream: Some(&upstream),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(());
    };
    let m = mixed(&f).await?;
    let base = format!("/v1/kb/{}", m.kb);
    let nobody = Uuid::now_v7();
    let job = |doc: &Value| -> TestResult<String> {
        Ok(format!("{base}/jobs/{}", text_at(doc, "/ingestJobId")?))
    };
    let document =
        |doc: &Value| -> TestResult<String> { Ok(format!("{base}/documents/{}", id(doc)?)) };
    let (job_open, job_hidden) = (job(&m.open)?, job(&m.hidden)?);
    let (open, hidden) = (document(&m.open)?, document(&m.hidden)?);
    upstream.calls()?;

    for (method, path, missing) in [
        (
            Method::DELETE,
            hidden.clone(),
            format!("{base}/documents/{nobody}"),
        ),
        (
            Method::GET,
            job_hidden.clone(),
            format!("{base}/jobs/{nobody}"),
        ),
        (
            Method::POST,
            format!("{job_hidden}/retry"),
            format!("{base}/jobs/{nobody}/retry"),
        ),
    ] {
        f.hidden(&f.member, method, &path, &missing, None).await?;
    }
    assert_eq!(upstream.calls()?, Vec::<String>::new());

    // The same editor on the open document, and the owner on the hidden one.
    for (who, doc, job, document) in [
        (&f.member, &m.open, &job_open, &open),
        (&f.owner, &m.hidden, &job_hidden, &hidden),
    ] {
        let job_id = text_at(doc, "/ingestJobId")?;
        let remote = text_at(doc, "/externalDocId")?;
        f.get(who, job).await?;
        f.ok(who, Method::POST, &format!("{job}/retry"), None)
            .await?;
        f.ok(who, Method::DELETE, document, None).await?;
        assert_eq!(
            upstream.calls()?,
            [
                format!("GET /v1/jobs/{job_id}"),
                format!("POST /v1/jobs/{job_id}/retry"),
                format!("DELETE /v1/documents/{remote}"),
            ]
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_connectors_configuration_never_leaves_the_server() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let kb = f.kb("Crawled").await?;
    f.share(kb, &f.member, "view").await?;
    let path = format!("/v1/kb/{kb}/connectors");
    let config = json!({
        "url": "https://svc:hunter2@docs.example.test:8443/private?token=hunter2#hunter2",
        "apiKey": "hunter2"
    });
    let create = async |name: &str, config: Option<&Value>| -> TestResult<Value> {
        let body = json!({ "kind": "webhook_feed", "name": name, "configJson": config });
        f.ok(&f.owner, Method::POST, &path, Some(body)).await
    };
    let created = create("Docs", Some(&config)).await?;
    let plain = create("Plain", None).await?;
    assert_eq!(at(&plain, "/sourceHost")?, &Value::Null);

    // The configuration is kept; only answers leave it out.
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.owner.id)).await?;
    let stored: Value = sqlx::query_scalar("SELECT config_json FROM kb_connectors WHERE id = $1")
        .bind(id(&created)?)
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    assert_eq!(stored, config);

    let sync = format!("{path}/{}/sync", id(&created)?);
    let items = json!({ "items": [{ "title": "", "contentText": "hunter2" }] });
    let run = f.ok(&f.owner, Method::POST, &sync, Some(items)).await?;
    assert_eq!(text_at(&run, "/status")?, "failed");
    let mut answers = vec![created.clone(), run];
    for who in [&f.owner, &f.member] {
        let listed = f.get(who, &path).await?;
        let connector = arr(&listed, "data")?
            .into_iter()
            .find(|connector| connector.get("id") == created.get("id"))
            .ok_or("connector not listed")?;
        assert_eq!(text_at(&connector, "/sourceHost")?, "docs.example.test");
        assert!(at(&connector, "/lastError")?.is_string());
        answers.push(listed);
        answers.push(
            f.get(who, &format!("{path}/{}/runs", id(&created)?))
                .await?,
        );
    }
    for answer in answers {
        let text = answer.to_string();
        // Match the URL parts with their delimiters: random UUIDs in the answer can contain "8443".
        for secret in ["hunter2", "configJson", ":8443", "/private", "svc:"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_project_shows_each_reader_the_bases_they_may_view() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let (seen, secret) = (f.kb("Seen").await?, f.kb("Secret").await?);
    f.share(seen, &f.member, "view").await?;
    let project = id(&f
        .ok(
            &f.owner,
            Method::POST,
            "/v1/projects",
            Some(json!({ "name": "Launch" })),
        )
        .await?)?;
    let base = format!("/v1/projects/{project}");
    let links = format!("{base}/kbs");
    let give = async |level: &str| {
        let body = json!({
            "principalKind": "user", "email": f.member.email, "accessLevel": level
        });
        f.ok(
            &f.owner,
            Method::POST,
            &format!("{base}/grants"),
            Some(body),
        )
        .await
    };
    let link = |kb: Uuid| Some(json!({ "kbId": kb }));
    let shown = async |who: &Person| -> TestResult<Vec<String>> {
        let listed = arr(&f.get(who, &links).await?, "data")?;
        let detail = f.get(who, &base).await?;
        let page = arr(&f.get(who, "/v1/projects").await?, "data")?;
        for count in [&detail, page.first().ok_or("no project")?] {
            assert_eq!(at(count, "/kbCount")?, &json!(listed.len()));
        }
        let mut names = listed
            .iter()
            .map(|kb| Ok(text_at(kb, "/name")?.to_owned()))
            .collect::<TestResult<Vec<_>>>()?;
        names.sort();
        Ok(names)
    };

    // Linking asks for edit on the project first, as before.
    give("view").await?;
    let res = call(&f.app, Method::POST, &links, &f.member.token, link(seen)).await?;
    assert!(res.status().is_client_error(), "{}", res.status());
    assert_eq!(shown(&f.owner).await?, Vec::<String>::new());

    // Then a member without any role may link what is shared with them, and nothing else.
    give("edit").await?;
    f.ok(&f.member, Method::POST, &links, link(seen)).await?;
    for kb in [secret, Uuid::now_v7()] {
        let res = call(&f.app, Method::POST, &links, &f.member.token, link(kb)).await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }
    f.ok(&f.owner, Method::POST, &links, link(secret)).await?;

    assert_eq!(shown(&f.owner).await?, ["Secret", "Seen"]);
    assert_eq!(shown(&f.member).await?, ["Seen"]);
    f.unshare(seen, &f.member).await?;
    assert_eq!(shown(&f.member).await?, Vec::<String>::new());
    assert_eq!(shown(&f.owner).await?, ["Secret", "Seen"]);
    Ok(())
}

#[tokio::test]
async fn counts_and_duplicates_leave_hidden_documents_out() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let m = mixed(&f).await?;
    let path = format!("/v1/kb/{}/diagnostics", m.kb);
    let (all, some) = (
        f.get(&f.owner, &path).await?,
        f.get(&f.member, &path).await?,
    );
    for (seen, count) in [(&all, 2), (&some, 1)] {
        assert_eq!(at(seen, "/totalDocuments")?, &json!(count), "{seen}");
        assert_eq!(at(seen, "/readyDocuments")?, &json!(count), "{seen}");
        assert_eq!(at(seen, "/duplicateDocuments")?, &json!(0), "{seen}");
    }
    assert_eq!(at(&all, "/lastIngestAt")?, at(&m.hidden, "/createdAt")?);
    assert_eq!(at(&some, "/lastIngestAt")?, at(&m.open, "/createdAt")?);

    // Pasting or uploading the hidden text again says nothing about the hidden copy.
    let base = format!("/v1/kb/{}", m.kb);
    let pasted = json!({ "title": "Copy", "contentText": HIDDEN_TEXT });
    let documents = format!("{base}/documents");
    let copy = f
        .ok(&f.member, Method::POST, &documents, Some(pasted.clone()))
        .await?;
    assert_eq!(at(&copy, "/duplicateOfDocId")?, &Value::Null, "{copy}");
    let path_of_copy = format!("{documents}/{}", id(&copy)?);
    let some = f.get(&f.member, &path).await?;
    assert_eq!(at(&some, "/duplicateDocuments")?, &json!(0), "{some}");
    assert_eq!(
        at(&f.get(&f.owner, &path).await?, "/duplicateDocuments")?,
        &json!(2)
    );
    f.ok(&f.member, Method::DELETE, &path_of_copy, None).await?;

    let upload = json!({
        "filename": "copy.txt", "title": "Copy", "dataBase64": BASE64.encode(HIDDEN_TEXT)
    });
    let uploads = format!("{base}/upload");
    let copy = f
        .ok(&f.member, Method::POST, &uploads, Some(upload.clone()))
        .await?;
    assert_eq!(at(&copy, "/duplicateOfDocId")?, &Value::Null, "{copy}");

    // Whoever may read the first copy is told about it.
    for (path, body) in [(&documents, pasted), (&uploads, upload)] {
        let copy = f.ok(&f.owner, Method::POST, path, Some(body)).await?;
        assert_eq!(at(&copy, "/duplicateOfDocId")?, at(&m.hidden, "/id")?);
    }
    Ok(())
}

#[tokio::test]
async fn a_sync_skips_only_the_copies_its_caller_may_read() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    for (by_owner, deduped) in [(false, 0), (true, 1)] {
        let m = mixed(&f).await?;
        let path = format!("/v1/kb/{}/connectors", m.kb);
        let body = json!({ "kind": "webhook_feed", "name": "Crawl" });
        let connector = id(&f.ok(&f.owner, Method::POST, &path, Some(body)).await?)?;
        let sync = format!("{path}/{connector}/sync");
        let item =
            |text: &str| Some(json!({ "items": [{ "title": "Item", "contentText": text }] }));
        let who = if by_owner { &f.owner } else { &f.member };
        let run = f.ok(who, Method::POST, &sync, item(HIDDEN_TEXT)).await?;
        assert_eq!(at(&run, "/itemsDeduped")?, &json!(deduped), "{run}");
        assert_eq!(at(&run, "/itemsIndexed")?, &json!(1 - deduped), "{run}");
        let run = f
            .ok(who, Method::POST, &sync, item("Bromo open notes."))
            .await?;
        assert_eq!(at(&run, "/itemsDeduped")?, &json!(1), "{run}");
    }
    Ok(())
}

#[tokio::test]
async fn downloads_of_a_persons_files_are_never_stored() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let file = json!({ "filename": "note.md", "dataBase64": BASE64.encode("A private note.") });
    let attachment = id(&f
        .ok(&f.owner, Method::POST, "/v1/files", Some(file.clone()))
        .await?)?;
    let project = id(&f
        .ok(
            &f.owner,
            Method::POST,
            "/v1/projects",
            Some(json!({ "name": "Launch" })),
        )
        .await?)?;
    let files = format!("/v1/projects/{project}/files");
    let project_file = id(&f.ok(&f.owner, Method::POST, &files, Some(file)).await?)?;
    let export = id(&f.ok(&f.owner, Method::POST, "/v1/me/exports", None).await?)?;
    for path in [
        format!("/v1/files/{attachment}/content"),
        format!("{files}/{project_file}/content"),
        format!("/v1/me/exports/{export}/download"),
    ] {
        let res = call(&f.app, Method::GET, &path, &f.owner.token, None).await?;
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        let cached = res.headers().get(header::CACHE_CONTROL);
        assert_eq!(
            cached.and_then(|value| value.to_str().ok()),
            Some("private, no-store"),
            "{path}"
        );
        assert!(!body_text(res).await?.is_empty());
    }
    Ok(())
}
