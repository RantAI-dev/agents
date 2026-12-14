//! A document that is stored here is read by the section, page or cursor that was asked for, over
//! REST and by the model alike; and a source has one number for the model and the reader.
use super::*;

const MANUAL: &str = "# Alpha\nAlpha text.\n\n# Beta\nBeta text.\n";

async fn manual(f: &Fx) -> TestResult<(Uuid, Uuid)> {
    let kb = f.kb("Manuals").await?;
    let body = json!({ "title": "Manual", "contentText": MANUAL, "pageCount": 2 });
    let path = format!("/v1/kb/{kb}/documents");
    let doc = f.ok(&f.owner, Method::POST, &path, Some(body)).await?;
    Ok((kb, id(&doc)?))
}

#[tokio::test]
async fn a_route_reads_the_part_that_was_asked_for() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let (kb, doc) = manual(&f).await?;
    let base = format!("/v1/kb/{kb}/documents/{doc}");
    let outline = f.get(&f.owner, &format!("{base}/structure")).await?;
    let section = arr(&outline, "sections")?.pop().ok_or("no section")?;
    assert_eq!(text_at(&section, "/title")?, "Beta");
    assert_eq!(at(&section, "/pageStart")?, &json!(2));
    let by_section = format!("section={}", text_at(&section, "/id")?);
    for query in [by_section.as_str(), "pageStart=2&pageEnd=2", "chunkStart=1"] {
        let part = f.get(&f.owner, &format!("{base}/content?{query}")).await?;
        let text = text_at(&part, "/text")?;
        assert!(text.contains("Beta text."), "{query}: {part}");
        assert!(!text.contains("Alpha"), "{query}: {part}");
        assert_eq!(at(&part, "/range/pageStart")?, &json!(2), "{query}");
        assert_eq!(at(&part, "/nextCursor")?, &Value::Null, "{query}");
    }
    for (query, field, code) in [
        ("section=sec-9", "section", "unknown_section"),
        ("cursor=nonsense", "cursor", "invalid_cursor"),
        ("pageStart=3", "pageStart", "page_out_of_range"),
        ("chunkStart=7", "chunkStart", "chunk_out_of_range"),
    ] {
        let path = format!("{base}/content?{query}");
        let res = call(&f.app, Method::GET, &path, &f.owner.token, None).await?;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{query}");
        let refusal: Value = body_json(res).await?;
        assert_eq!(text_at(&refusal, "/error/errors/0/field")?, field);
        assert_eq!(text_at(&refusal, "/error/errors/0/code")?, code);
    }

    // A long document is read to its end through its cursors.
    let text = "é\"ok\"\n".repeat(400);
    let long = id(&f.doc(kb, "Long", &text, &[]).await?)?;
    let base = format!("/v1/kb/{kb}/documents/{long}/content?maxChars=1000");
    let (mut read, mut next) = (String::new(), String::new());
    for _ in 0..10 {
        let part = f.get(&f.owner, &format!("{base}{next}")).await?;
        read.push_str(text_at(&part, "/text")?);
        let cursor = at(&part, "/nextCursor")?;
        assert_eq!(at(&part, "/truncated")?, &json!(cursor.is_string()));
        let Some(cursor) = cursor.as_str() else {
            break;
        };
        next = format!("&cursor={cursor}");
    }
    assert_eq!(read, text);
    Ok(())
}

struct Turn<'a> {
    f: &'a Fx,
    model: &'a Model,
    chat: Uuid,
    kb: Uuid,
}

impl Turn<'_> {
    /// Asks `question` while the model plays `script`, then an answer.
    async fn ask(&self, question: &str, mut script: Vec<String>) -> TestResult {
        script.push(says("Done."));
        self.model.play(script, &[])?;
        let body = json!({ "content": question, "kbIds": [self.kb] });
        self.f.ask(&self.f.owner, self.chat, body).await?;
        Ok(())
    }

    /// What one tool call gives the model.
    async fn tool(&self, name: &str, args: Value) -> TestResult<Value> {
        self.ask("Please look.", vec![calls("call", name, &args)])
            .await?;
        Ok(serde_json::from_str(&self.model.tool_result("call")?)?)
    }

    /// The citations saved with the last answer.
    async fn saved(&self) -> TestResult<Vec<Value>> {
        let detail = self
            .f
            .get(&self.f.owner, &format!("/v1/chats/{}", self.chat))
            .await?;
        arr(
            arr(&detail, "messages")?.last().ok_or("no message")?,
            "citations",
        )
    }
}

async fn turn<'a>(f: &'a Fx, model: &'a Model, kb: Uuid) -> TestResult<Turn<'a>> {
    let chat = f.chat(&f.owner, json!({ "title": "Turn" })).await?;
    Ok(Turn { f, model, chat, kb })
}

#[tokio::test]
async fn the_model_reads_the_part_it_asked_for() -> TestResult {
    let model = Model::spawn().await?;
    let Some(f) = Fx::with(Backends {
        model: Some(&model),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(());
    };
    let (kb, doc) = manual(&f).await?;
    let turn = turn(&f, &model, kb).await?;
    let read = async |args: Value| -> TestResult<Value> {
        let mut args = args;
        args.as_object_mut()
            .ok_or("no object")?
            .insert("documentId".to_owned(), json!(doc));
        turn.tool("kb_read", args).await
    };
    for args in [json!({ "section": "sec-2" }), json!({ "pageStart": 2 })] {
        let part = read(args).await?;
        assert!(text_at(&part, "/text")?.contains("Beta text."), "{part}");
        assert!(!part.to_string().contains("Alpha"), "{part}");
    }
    for (args, code) in [
        (json!({ "section": "sec-9" }), "unknown_section"),
        (json!({ "cursor": "nonsense" }), "invalid_cursor"),
        (json!({ "pageStart": "two" }), "invalid_arguments"),
    ] {
        let refusal = read(args).await?;
        assert_eq!(text_at(&refusal, "/error")?, code);
        assert!(!refusal.to_string().contains("Alpha"), "{refusal}");
    }

    // Text that grows when it is written as JSON still arrives whole, piece after piece.
    let text = "\"a\"\n\"b\"\n".repeat(2_500);
    let long = id(&f.doc(kb, "Long", &text, &[]).await?)?;
    let first = turn.tool("kb_read", json!({ "documentId": long })).await?;
    let cursor = text_at(&first, "/nextCursor")?;
    let second = turn
        .tool("kb_read", json!({ "documentId": long, "cursor": cursor }))
        .await?;
    let read = format!(
        "{}{}",
        text_at(&first, "/text")?,
        text_at(&second, "/text")?
    );
    assert!(read.len() > 10_000, "{}", read.len());
    assert!(text.starts_with(&read));
    Ok(())
}

fn doc_ids(result: &Value) -> TestResult<Vec<Value>> {
    arr(result, "hits")?
        .iter()
        .map(|hit| Ok(at(hit, "/docId")?.clone()))
        .collect()
}

#[tokio::test]
async fn a_search_in_named_documents_finds_nothing_else() -> TestResult {
    let model = Model::spawn().await?;
    let Some(f) = Fx::with(Backends {
        model: Some(&model),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(());
    };
    let kb = f.kb("Local").await?;
    let one = id(&f.doc(kb, "One", "Merapi budget one.", &[]).await?)?;
    let two = id(&f.doc(kb, "Two", "Merapi budget two.", &[]).await?)?;
    let stranger = format!("user:{}", Uuid::now_v7());
    let hidden = id(&f
        .doc(kb, "Hidden", "Merapi budget three.", &[stranger])
        .await?)?;
    let turn = turn(&f, &model, kb).await?;
    let search = async |ids: Value| -> TestResult<Vec<Value>> {
        let args = json!({ "query": "Merapi budget", "documentIds": ids });
        doc_ids(&turn.tool("kb_search", args).await?)
    };
    assert_eq!(search(json!([])).await?.len(), 2);
    assert_eq!(search(json!([one])).await?, [json!(one)]);
    assert_eq!(search(json!([two, hidden])).await?, [json!(two)]);
    assert_eq!(search(json!([hidden])).await?, Vec::<Value>::new());
    Ok(())
}

#[tokio::test]
async fn a_named_document_stays_named_at_the_service_and_when_it_is_away() -> TestResult {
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
    let one = id(&f.doc(kb, "One", "Merapi budget one.", &[]).await?)?;
    f.doc(kb, "Two", "Merapi budget two.", &[]).await?;
    for job in 1..=2 {
        f.get(&f.owner, &format!("/v1/kb/{kb}/jobs/rkb_job_{job}"))
            .await?;
    }
    upstream.set(|state| state.search = json!({ "chunks": [] }))?;
    let turn = turn(&f, &model, kb).await?;
    let args = json!({ "query": "Merapi budget", "documentIds": [one] });
    turn.tool("kb_search", args.clone()).await?;
    let mut asked = Value::Null;
    upstream.set(|state| asked = state.searches.last().cloned().unwrap_or_default())?;
    assert_eq!(at(&asked, "/documentIds")?, &json!(["rkb_doc_1"]));

    // One the service never got: naming nothing there would search in everything.
    upstream.set(|state| state.fail = vec![("POST /v1/documents".to_owned(), 500)])?;
    let path = format!("/v1/kb/{kb}/documents");
    let body = json!({ "title": "Lost", "contentText": "Merapi budget lost." });
    let lost = id(&f.ok(&f.owner, Method::POST, &path, Some(body)).await?)?;
    upstream.set(|state| state.searches.clear())?;
    let named = json!({ "query": "Merapi budget", "documentIds": [lost] });
    let found = turn.tool("kb_search", named).await?;
    assert_eq!(doc_ids(&found)?, Vec::<Value>::new());
    let mut asked = Vec::new();
    upstream.set(|state| asked = std::mem::take(&mut state.searches))?;
    assert!(
        asked.iter().all(|ask| ask.get("documentIds").is_none()),
        "{asked:?}"
    );
    assert_eq!(asked.len(), 1, "only the search before the turn");

    upstream.set(|state| state.refuse = Some(503))?;
    let found = turn.tool("kb_search", args).await?;
    assert_eq!(doc_ids(&found)?, [json!(one)], "{found}");
    Ok(())
}

/// Several calls in one answer of the model.
fn calls_at_once(all: &[(&str, &str, Value)]) -> String {
    let calls: Vec<Value> = (0..)
        .zip(all)
        .map(|(index, (id, name, args)): (usize, _)| {
            json!({
                "index": index, "id": id, "type": "function",
                "function": { "name": name, "arguments": args.to_string() }
            })
        })
        .collect();
    let chunk = json!({ "choices": [{ "delta": { "tool_calls": calls } }] });
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

/// Whatever number the model saw next to a source, the saved answer lists that source under it.
#[tokio::test]
async fn a_source_has_one_number_for_the_model_and_the_reader() -> TestResult {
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
    let mut docs = Vec::new();
    for name in ["A", "B", "C"] {
        docs.push(id(&f.doc(kb, name, name, &[]).await?)?);
    }
    let found = |numbers: &[usize]| {
        let chunks: Vec<Value> = numbers
            .iter()
            .map(|n| {
                json!({ "id": n, "documentId": format!("rkb_doc_{n}"), "page": 1,
                        "content": format!("passage {n}") })
            })
            .map(|mut chunk| {
                // The service names its chunks with strings.
                if let Some(id) = chunk.get_mut("id") {
                    *id = json!(id.to_string());
                }
                chunk
            })
            .collect();
        json!({ "chunks": chunks })
    };
    // The search before the turn finds A and B. Every search of the model finds B again, twice, and
    // C between them.
    upstream.set(|state| {
        state.search = found(&[2, 3, 2, 1]);
        state.first_search = Some(found(&[1, 2, 1]));
    })?;
    let turn = turn(&f, &model, kb).await?;
    let query = json!({ "query": "passages" });
    let first = docs.first().ok_or("no document")?;
    turn.ask(
        "passage",
        vec![
            calls_at_once(&[
                ("s1", "kb_search", query.clone()),
                ("r1", "kb_read", json!({ "documentId": first })),
                ("s2", "kb_search", query.clone()),
            ]),
            calls("r2", "kb_read", &json!({ "documentId": first })),
            calls("s3", "kb_search", &query),
        ],
    )
    .await?;

    let saved = turn.saved().await?;
    let by_index = |index: &Value| -> TestResult<&Value> {
        let mut named = saved.iter().filter(|cite| cite.get("index") == Some(index));
        match (named.next(), named.next()) {
            (Some(cite), None) => Ok(cite),
            _ => Err(format!("not one source {index} in {saved:?}").into()),
        }
    };
    for call in ["s1", "s2", "s3"] {
        let result: Value = serde_json::from_str(&model.tool_result(call)?)?;
        let hits = arr(&result, "hits")?;
        assert_eq!(hits.len(), 3, "{call}: {result}");
        for hit in &hits {
            let cite = by_index(at(hit, "/index")?)?;
            for key in ["/docId", "/snippet", "/evidenceId"] {
                assert_eq!(at(hit, key)?, at(cite, key)?, "{call}");
            }
        }
    }
    for call in ["r1", "r2"] {
        let result: Value = serde_json::from_str(&model.tool_result(call)?)?;
        let cite = by_index(at(&result, "/index")?)?;
        assert_eq!(at(cite, "/snippet")?, at(&result, "/text")?, "{call}");
        assert!(at(cite, "/evidenceId")?.is_string(), "{call}");
    }
    let order: Vec<&Value> = saved.iter().filter_map(|cite| cite.get("index")).collect();
    assert_eq!(order, [&json!(1), &json!(2), &json!(3), &json!(4)]);
    Ok(())
}

/// A PDF with one line of text on each page, small enough to be written by hand.
fn pdf(lines: &[&str]) -> Vec<u8> {
    let first_page = 4;
    let kids: Vec<String> = (0..lines.len())
        .map(|at| format!("{} 0 R", first_page + 2 * at))
        .collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            lines.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    for (at, line) in lines.iter().enumerate() {
        let content = first_page + 2 * at + 1;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 4000 200] /Contents {content} 0 R \
               /Resources << /Font << /F1 3 0 R >> >> >>"
        ));
        let stream = format!("BT /F1 12 Tf 20 100 Td ({line}) Tj ET");
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
    }
    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (at, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{object}\nendobj\n", at + 1));
    }
    let start = out.len();
    out.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n",
        objects.len() + 1
    ));
    for offset in offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n",
        objects.len() + 1
    ));
    out.into_bytes()
}

#[tokio::test]
async fn every_page_of_a_pdf_is_found_where_it_is() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let kb = f.kb("Manuals").await?;
    let lines = [
        "The first page talks about Merbabu and goes on about it for a good while, twice.",
        // Much longer, so that its first words are in the first half of the whole text.
        &format!(
            "Lawu. {}",
            "The second page has many more words to count. ".repeat(6)
        ),
    ];
    let body = json!({ "filename": "hills.pdf", "dataBase64": BASE64.encode(pdf(&lines)) });
    let path = format!("/v1/kb/{kb}/upload");
    let doc = f.ok(&f.owner, Method::POST, &path, Some(body)).await?;
    assert_eq!(at(&doc, "/pageCount")?, &json!(2), "{doc}");
    assert_eq!(text_at(&doc, "/status")?, "ready", "{doc}");
    let doc = id(&doc)?;
    let base = format!("/v1/kb/{kb}/documents/{doc}");
    for (page, word, other) in [(1, "Merbabu", "Lawu"), (2, "Lawu", "Merbabu")] {
        let part = f
            .get(&f.owner, &format!("{base}/content?pageStart={page}"))
            .await?;
        let text = text_at(&part, "/text")?;
        assert!(text.contains(word) && !text.contains(other), "{part}");
        assert_eq!(at(&part, "/range/pageStart")?, &json!(page));
        // The receipt of a search names the page its words are on.
        let body = json!({ "query": word, "kbIds": [kb] });
        let found = f
            .ok(&f.owner, Method::POST, "/v1/kb/search", Some(body))
            .await?;
        assert_eq!(at(&found, "/hits/0/page")?, &json!(page), "{found}");
        let receipt = text_at(&found, "/hits/0/evidenceId")?;
        let receipt = f.get(&f.owner, &format!("/v1/evidence/{receipt}")).await?;
        assert!(text_at(&receipt, "/pageText")?.contains(word), "{receipt}");
    }
    Ok(())
}

/// The service has the text, so nobody here reads the file. Its pages are counted all the same.
#[tokio::test]
async fn a_file_sent_to_the_service_has_its_page_count() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = sync::remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Manuals").await?;
    let path = format!("/v1/kb/{kb}/upload");
    for (name, bytes, pages) in [
        ("hills.pdf", pdf(&["Merbabu", "Lawu", "Merapi"]), 3),
        ("hills.txt", b"Merbabu".to_vec(), 1),
        ("broken.pdf", b"%PDF-1.4 not really".to_vec(), 1),
    ] {
        let body = json!({ "filename": name, "dataBase64": BASE64.encode(bytes) });
        let doc = f.ok(&f.owner, Method::POST, &path, Some(body)).await?;
        assert_eq!(at(&doc, "/pageCount")?, &json!(pages), "{doc}");
    }
    Ok(())
}
