//! A key or a setting of the service that is wrong is for the operator to repair. A reader hears that
//! knowledge cannot be used now, not that they may not read or that there is nothing to find.
use super::*;

use std::io::Write;

use tracing::subscriber::DefaultGuard;

/// What this thread logs.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut log) = self.0.lock() {
            log.extend_from_slice(line);
        }
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    fn listen() -> (Self, DefaultGuard) {
        let log = Self::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish();
        (log, tracing::subscriber::set_default(subscriber))
    }

    /// The errors since the last time this was asked.
    fn errors(&self) -> TestResult<Vec<String>> {
        let log = std::mem::take(&mut *self.0.lock().map_err(|_| "poisoned")?);
        let lines = String::from_utf8(log)?;
        let errors = lines.lines().filter(|l| l.contains("\"level\":\"ERROR\""));
        Ok(errors.map(str::to_owned).collect())
    }

    fn one_error(&self, word: &str) -> TestResult {
        let errors = self.errors()?;
        assert_eq!(errors.len(), 1, "{errors:?}");
        let error = errors.first().map_or("", String::as_str);
        assert!(error.contains(word), "{error}");
        // Neither the key nor what was asked for.
        assert!(!error.contains("rkb_secret"), "{error}");
        assert!(!error.contains("Budget"), "{error}");
        Ok(())
    }
}

const SCOPES: &str = "kb:read,kb:write,kb:assert-principals";
const SEMERU: &str = "# Semeru heading\n\nSemeru budget is 99 locally.";

async fn failure(f: &Fx, method: Method, path: &str, body: Option<Value>) -> TestResult<String> {
    let res = call(&f.app, method, path, &f.owner.token, body).await?;
    let status = res.status().as_u16();
    let error: Value = body_json(res).await?;
    Ok(format!("{status} {}", text_at(&error, "/error/code")?))
}

#[tokio::test]
async fn a_refused_key_is_not_a_missing_document() -> TestResult {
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
    let doc = id(&f.doc(kb, "Budget", SEMERU, &[]).await?)?;
    let (log, _guard) = Log::listen();
    let query = || Some(json!({ "query": {} }));
    for (status, expected) in [
        (401, "502 upstream_failed"),
        (403, "502 upstream_failed"),
        (404, "404 not_found"),
    ] {
        upstream.set(|state| {
            state.fail = vec![
                ("GET /v1/documents/".to_owned(), status),
                ("GET /v1/tables".to_owned(), status),
            ];
        })?;
        for read in ["structure", "content", "intelligence", "tables", "file"] {
            let path = format!("/v1/kb/{kb}/documents/{doc}/{read}");
            let got = failure(&f, Method::GET, &path, None).await?;
            assert_eq!(got, expected, "{status} {read}");
            if status == 404 {
                assert!(log.errors()?.is_empty(), "{read}");
            } else {
                log.one_error(SCOPES)?;
            }
        }
        let path = format!("/v1/kb/{kb}/tables/t1/query");
        let got = failure(&f, Method::POST, &path, query()).await?;
        assert_eq!(got, expected, "{status} query");
        log.errors()?;
    }
    Ok(())
}

#[tokio::test]
async fn a_search_says_that_the_service_refused_us() -> TestResult {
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
    f.doc(kb, "Budget", SEMERU, &[]).await?;
    for (status, reason) in [
        (401, "upstream_refused_our_key"),
        (403, "upstream_refused_our_key"),
        (400, "upstream_gave_no_results"),
    ] {
        upstream.set(|state| state.refuse = Some(status))?;
        let body = json!({ "query": "Semeru", "kbIds": [kb] });
        let found = f
            .ok(&f.owner, Method::POST, "/v1/kb/search", Some(body))
            .await?;
        assert_eq!(at(&found, "/hits")?, &json!([]), "{status}");
        let expected = json!([{ "component": "rantai_kb", "reason": reason }]);
        assert_eq!(at(&found, "/degrades")?, &expected, "{status}");
    }
    Ok(())
}

#[tokio::test]
async fn the_model_hears_that_knowledge_is_unavailable() -> TestResult {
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
    let doc = id(&f.doc(kb, "Budget", SEMERU, &[]).await?)?;
    let tools = [
        ("kb_search", json!({ "query": "Semeru" })),
        ("kb_read", json!({ "documentId": doc })),
        ("kb_outline", json!({ "documentId": doc })),
        ("kb_query_table", json!({ "tableId": "t1", "query": {} })),
    ];
    for (status, table) in [(403, "kb_unavailable"), (404, "table_not_found")] {
        upstream.set(|state| {
            state.refuse = Some(status);
            state.fail = vec![("GET /v1/tables/".to_owned(), status)];
        })?;
        let mut script: Vec<String> = tools
            .iter()
            .map(|(name, args)| calls(name, name, args))
            .collect();
        script.push(says("Sorry."));
        model.play(script, &[])?;
        let chat = f.chat(&f.owner, json!({ "title": "Turn" })).await?;
        let question = json!({ "content": "Anything new?", "kbIds": [kb] });
        let stream = f.ask(&f.owner, chat, question).await?;
        let refused = status == 403;
        for (tool, _) in &tools {
            let given = model.tool_result(tool)?;
            assert!(!given.contains("Semeru"), "{status} {tool}: {given}");
            if refused {
                assert_eq!(given, r#"{"error":"kb_unavailable"}"#, "{tool}");
            }
        }
        assert!(model.tool_result("kb_query_table")?.contains(table));
        let told = stream.matches("Knowledge backend unavailable").count();
        assert_eq!(told, if refused { tools.len() } else { 0 }, "{stream}");
    }
    Ok(())
}

async fn capabilities(upstream: &Upstream) -> TestResult<Option<Value>> {
    let Some(f) = Fx::with(Backends {
        upstream: Some(upstream),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(None);
    };
    Ok(Some(f.get(&f.owner, "/v1/kb/capabilities").await?))
}

#[tokio::test]
async fn capabilities_name_what_is_wrong_with_the_key() -> TestResult {
    let upstream = Upstream::spawn().await?;
    for (status, healthy, problem) in [
        (None, true, Value::Null),
        (Some(401), false, json!("key_rejected")),
        (Some(403), false, json!("key_scope_missing")),
        // Not about the key.
        (Some(500), true, Value::Null),
    ] {
        let fail = status.map(|status| ("GET /v1/documents".to_owned(), status));
        upstream.set(|state| state.fail = fail.into_iter().collect())?;
        let Some(shown) = capabilities(&upstream).await? else {
            return Ok(());
        };
        assert_eq!(at(&shown, "/configProblem")?, &problem, "{status:?}");
        assert_eq!(at(&shown, "/healthy")?, &json!(healthy), "{status:?}");
    }
    Ok(())
}

#[tokio::test]
async fn the_key_is_asked_about_once_a_minute_and_for_somebody() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = Fx::with(Backends {
        upstream: Some(&upstream),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(());
    };
    let key = "GET /v1/documents";
    for checks in [1, 0] {
        f.get(&f.owner, "/v1/kb/capabilities").await?;
        let calls = upstream.calls()?;
        let asked = calls.iter().filter(|call| *call == key).count();
        assert_eq!(asked, checks, "{calls:?}");
        assert_eq!(calls.len(), 2 + checks, "{calls:?}");
    }
    // Without a principal the service has nothing to check the third scope for.
    let state = upstream.shared.lock().map_err(|_| "poisoned")?;
    assert!(state.principals.starts_with("user:"));
    Ok(())
}

#[tokio::test]
async fn the_server_logs_a_wrong_key_when_it_starts() -> TestResult {
    let upstream = Upstream::spawn().await?;
    for (status, word) in [(401, "does not accept"), (403, "lacks a scope")] {
        upstream.set(|state| state.fail = vec![("GET /v1/documents".to_owned(), status)])?;
        let service = RantaiKbService::with_pinned_origin(&upstream.origin, "rkb_secret")?;
        let state = AppState {
            rantai_kb: Some(Arc::new(service)),
            ..AppState::default()
        };
        let (log, _guard) = Log::listen();
        tokio::time::timeout(LONG, agents_server::check_knowledge_key(state)).await?;
        let errors = log.errors()?;
        assert_eq!(errors.len(), 1, "{errors:?}");
        let error = errors.first().map_or("", String::as_str);
        for part in [word, SCOPES, "RANTAI_KB_API_KEY"] {
            assert!(error.contains(part), "{error}");
        }
        assert!(!error.contains("rkb_secret"), "{error}");
    }
    Ok(())
}

#[tokio::test]
async fn capabilities_promise_no_more_than_the_upload_takes() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let own = 16 * 1024 * 1024;
    for (theirs, expected) in [(256 * 1024 * 1024, own), (1024, 1024), (0, own)] {
        let formats = json!({ "extensions": ["pdf"], "maxFileBytes": theirs });
        upstream.set(|state| {
            state.answers.insert("GET /v1/formats".to_owned(), formats);
        })?;
        let Some(shown) = capabilities(&upstream).await? else {
            return Ok(());
        };
        assert_eq!(at(&shown, "/maxFileBytes")?, &json!(expected), "{theirs}");
    }
    Ok(())
}

#[tokio::test]
async fn a_file_the_service_will_not_take_twice_is_for_the_log_only() -> TestResult {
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
    let doc = id(&f.doc(kb, "Budget", SEMERU, &[]).await?)?;
    let upload = format!("/v1/kb/{kb}/upload");
    let body = || Some(json!({ "filename": "Budget.txt", "dataBase64": BASE64.encode("Same.") }));
    let (log, _guard) = Log::listen();

    upstream.set(|state| state.fail = vec![("POST /v1/documents".to_owned(), 409)])?;
    let got = failure(&f, Method::POST, &upload, body()).await?;
    assert_eq!(got, "502 upstream_failed");
    log.one_error("KB_UPLOAD_DEDUPE=off")?;

    // A job that cannot be retried is a `409` too, and means that the text has to be sent again.
    upstream.set(|state| {
        state
            .fail
            .push(("POST /v1/jobs/rkb_job_1/retry".to_owned(), 409));
    })?;
    let again = format!("/v1/kb/{kb}/documents/{doc}/reindex");
    let got = failure(&f, Method::POST, &again, None).await?;
    assert_eq!(got, "502 upstream_failed");
    log.one_error("KB_UPLOAD_DEDUPE=off")?;

    upstream.set(|state| state.fail.retain(|(call, _)| call != "POST /v1/documents"))?;
    f.ok(&f.owner, Method::POST, &again, None).await?;
    assert!(log.errors()?.is_empty());
    Ok(())
}
