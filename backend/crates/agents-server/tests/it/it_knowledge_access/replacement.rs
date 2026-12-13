//! A document that is indexed again has two copies at the service for a while. The old one is served
//! until the new one is ready, neither is ever left without a name, and an end that was stored once
//! stands.
use super::sync::{RETRY, feed, items, remote, set, tally};
use super::*;

use std::collections::BTreeSet;

/// A ready document, and a service that can only index it as a new one.
pub(super) async fn ready(f: &Fx, upstream: &Upstream, kb: Uuid) -> TestResult<Uuid> {
    let doc = f.doc(kb, "Terms", "Secret terms.", &[]).await?;
    f.poll(kb, text_at(&doc, "/ingestJobId")?).await?;
    upstream.set(|state| state.fail = vec![(RETRY.to_owned(), 404)])?;
    upstream.calls()?;
    id(&doc)
}

impl Fx {
    pub(super) async fn poll(&self, kb: Uuid, job: &str) -> TestResult<Value> {
        self.get(&self.owner, &format!("/v1/kb/{kb}/jobs/{job}"))
            .await
    }

    pub(super) async fn reindex(&self, kb: Uuid, doc: Uuid) -> TestResult<Value> {
        let path = format!("/v1/kb/{kb}/documents/{doc}/reindex");
        self.ok(&self.owner, Method::POST, &path, None).await
    }

    pub(super) async fn documents(&self, kb: Uuid) -> TestResult<Vec<Value>> {
        let listed = self
            .get(&self.owner, &format!("/v1/kb/{kb}/documents"))
            .await?;
        arr(&listed, "data")
    }
}

pub(super) fn deletes(calls: &[String]) -> BTreeSet<String> {
    calls
        .iter()
        .filter_map(|call| call.strip_prefix("DELETE /v1/documents/"))
        .map(str::to_owned)
        .collect()
}

// ---------------------------------------------------------------------------
// Two copies
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_old_copy_is_served_until_the_new_one_is_ready() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let doc = ready(&f, &upstream, kb).await?;
    upstream.job("rkb_job_2", "running", None)?;
    let chunk = |id: &str| json!({ "id": id, "documentId": id, "content": "Terms.", "page": 1 });
    upstream.set(|state| {
        state.search = json!({ "chunks": [chunk("rkb_doc_1"), chunk("rkb_doc_2")] });
    })?;
    let hits = async || -> TestResult<usize> {
        let body = json!({ "query": "terms", "kbIds": [kb] });
        let path = "/v1/kb/search";
        let found = f.ok(&f.owner, Method::POST, path, Some(body)).await?;
        Ok(arr(&found, "hits")?.len())
    };

    let pending = f.reindex(kb, doc).await?;
    assert_eq!(text_at(&pending, "/status")?, "indexing");
    assert_eq!(text_at(&pending, "/externalDocId")?, "rkb_doc_1");
    assert_eq!(text_at(&pending, "/ingestJobId")?, "rkb_job_2");
    let job = f.poll(kb, "rkb_job_2").await?;
    assert_eq!(text_at(&job, "/documentStatus")?, "indexing");
    assert_eq!(hits().await?, 1, "the old copy, and only that one");
    f.get(
        &f.owner,
        &format!("/v1/kb/{kb}/documents/{doc}/content?pageStart=1"),
    )
    .await?;
    let calls = upstream.calls()?;
    assert!(
        calls.contains(&"GET /v1/documents/rkb_doc_1/content".to_owned()),
        "{calls:?}"
    );
    f.drain().await?;
    assert_eq!(deletes(&upstream.calls()?), BTreeSet::new());

    upstream.job("rkb_job_2", "succeeded", None)?;
    let job = f.poll(kb, "rkb_job_2").await?;
    assert_eq!(text_at(&job, "/documentStatus")?, "ready");
    let now = f.document(kb, doc).await?;
    assert_eq!(text_at(&now, "/status")?, "ready");
    assert_eq!(text_at(&now, "/externalDocId")?, "rkb_doc_2");
    assert_eq!(hits().await?, 1);
    f.drain().await?;
    assert_eq!(deletes(&upstream.calls()?), set(&["rkb_doc_1"]));
    assert_eq!(f.pending().await?, BTreeSet::new());
    Ok(())
}

#[tokio::test]
async fn a_reindex_that_fails_keeps_the_old_copy_and_says_so() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let doc = ready(&f, &upstream, kb).await?;
    upstream.job("rkb_job_2", "failed", Some("No text found."))?;
    f.reindex(kb, doc).await?;
    // Asked twice: whoever asks second finds an end that is already stored.
    for _ in 0..2 {
        let job = f.poll(kb, "rkb_job_2").await?;
        assert_eq!(text_at(&job, "/job/status")?, "failed");
        assert_eq!(text_at(&job, "/documentStatus")?, "ready");
        let now = f.document(kb, doc).await?;
        assert_eq!(text_at(&now, "/status")?, "ready");
        assert_eq!(text_at(&now, "/externalDocId")?, "rkb_doc_1");
        let message = text_at(&now, "/errorMessage")?;
        assert!(message.contains("No text found."), "{message}");
    }
    f.drain().await?;
    assert_eq!(deletes(&upstream.calls()?), set(&["rkb_doc_2"]));

    // The next one is a whole new try, and nothing of the failure stays.
    f.reindex(kb, doc).await?;
    f.poll(kb, "rkb_job_3").await?;
    let now = f.document(kb, doc).await?;
    assert_eq!(text_at(&now, "/externalDocId")?, "rkb_doc_3");
    assert_eq!(at(&now, "/errorMessage")?, &Value::Null);

    // A document that had failed before has nothing to fall back to.
    f.sql(
        "UPDATE kb_documents SET status = 'failed' WHERE id = $1",
        doc,
    )
    .await?;
    upstream.job("rkb_job_4", "failed", Some("Still no text."))?;
    f.reindex(kb, doc).await?;
    let job = f.poll(kb, "rkb_job_4").await?;
    assert_eq!(text_at(&job, "/documentStatus")?, "failed");
    assert_eq!(
        text_at(&f.document(kb, doc).await?, "/externalDocId")?,
        "rkb_doc_3"
    );
    Ok(())
}

#[tokio::test]
async fn a_second_reindex_replaces_the_copy_that_was_on_its_way() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let doc = ready(&f, &upstream, kb).await?;
    upstream.job("rkb_job_2", "running", None)?;
    f.reindex(kb, doc).await?;
    f.reindex(kb, doc).await?;
    assert_eq!(deletes(&upstream.calls()?), set(&["rkb_doc_2"]));
    let now = f.document(kb, doc).await?;
    assert_eq!(text_at(&now, "/externalDocId")?, "rkb_doc_1");
    f.poll(kb, "rkb_job_3").await?;
    let now = f.document(kb, doc).await?;
    assert_eq!(text_at(&now, "/externalDocId")?, "rkb_doc_3");
    f.drain().await?;
    assert_eq!(deletes(&upstream.calls()?), set(&["rkb_doc_1"]));
    Ok(())
}

#[tokio::test]
async fn deleting_while_a_document_is_replaced_takes_both_copies() -> TestResult {
    for whole_base in [false, true] {
        let upstream = Upstream::spawn().await?;
        let Some(f) = remote(&upstream).await? else {
            return Ok(());
        };
        let kb = f.kb("Remote").await?;
        let doc = ready(&f, &upstream, kb).await?;
        upstream.job("rkb_job_2", "running", None)?;
        f.reindex(kb, doc).await?;
        let path = if whole_base {
            format!("/v1/kb/{kb}")
        } else {
            format!("/v1/kb/{kb}/documents/{doc}")
        };
        f.ok(&f.owner, Method::DELETE, &path, None).await?;
        f.drain().await?;
        let deleted = deletes(&upstream.calls()?);
        assert_eq!(deleted, set(&["rkb_doc_1", "rkb_doc_2"]), "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn a_base_deleted_while_a_reindex_is_stored_takes_the_new_copy_along() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let doc = ready(&f, &upstream, kb).await?;
    upstream.job("rkb_job_2", "running", None)?;
    // The document is locked, so the reindex stops in the middle of its transaction.
    let mut lock = f.pool.begin_tenant(f.tenant, Some(f.owner.id)).await?;
    sqlx::query("SELECT 1 FROM kb_documents WHERE id = $1 FOR UPDATE")
        .bind(doc)
        .execute(lock.conn())
        .await?;
    let held: String = sqlx::query_scalar("SELECT pg_current_xact_id()::xid::text")
        .fetch_one(lock.conn())
        .await?;
    let reindex = f.reindex(kb, doc);
    let base = format!("/v1/kb/{kb}");
    let delete = async {
        let blocked = "SELECT EXISTS(SELECT 1 FROM pg_locks \
                       WHERE NOT granted AND transactionid::text = $1)";
        while !sqlx::query_scalar::<_, bool>(blocked)
            .bind(&held)
            .fetch_one(f.pool.raw_pool())
            .await?
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let delete = f.ok(&f.owner, Method::DELETE, &base, None);
        let release = async {
            // Until the delete waits too.
            tokio::time::sleep(Duration::from_millis(700)).await;
            lock.commit().await?;
            TestResult::Ok(())
        };
        let (deleted, released) = tokio::join!(delete, release);
        released?;
        deleted
    };
    let (reindexed, deleted) = tokio::join!(reindex, delete);
    reindexed?;
    deleted?;
    f.drain().await?;
    let deleted = deletes(&upstream.calls()?);
    assert_eq!(deleted, set(&["rkb_doc_1", "rkb_doc_2"]));
    Ok(())
}

#[tokio::test]
async fn a_reindex_that_ends_after_its_base_is_gone_takes_its_copy_along() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let doc = ready(&f, &upstream, kb).await?;
    upstream.set(|state| state.hold = Some("POST /v1/documents".to_owned()))?;
    let path = format!("/v1/kb/{kb}/documents/{doc}/reindex");
    let reindex = call(&f.app, Method::POST, &path, &f.owner.token, None);
    let delete = async {
        upstream.held(1).await?;
        let base = format!("/v1/kb/{kb}");
        f.ok(&f.owner, Method::DELETE, &base, None).await?;
        upstream.release(1)
    };
    let (reindexed, deleted) = tokio::join!(reindex, delete);
    deleted?;
    assert_eq!(reindexed?.status(), StatusCode::NOT_FOUND);
    f.drain().await?;
    let deleted = deletes(&upstream.calls()?);
    assert_eq!(deleted, set(&["rkb_doc_1", "rkb_doc_2"]));
    Ok(())
}

#[tokio::test]
async fn a_document_known_only_by_its_job_leaves_nothing_behind() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let app = f.without_service();
    for (whole_base, number) in [(false, 1), (true, 2)] {
        let kb = f.kb("Remote").await?;
        let doc = id(&f.doc(kb, "Old", "Old text.", &[]).await?)?;
        f.sql(
            "UPDATE kb_documents SET external_doc_id = NULL WHERE id = $1",
            doc,
        )
        .await?;
        let path = if whole_base {
            format!("/v1/kb/{kb}")
        } else {
            format!("/v1/kb/{kb}/documents/{doc}")
        };
        // The service cannot be asked what the job was about.
        let res = call(&app, Method::DELETE, &path, &f.owner.token, None).await?;
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        upstream.calls()?;
        f.drain().await?;
        let remote = format!("rkb_doc_{number}");
        assert_eq!(deletes(&upstream.calls()?), set(&[&remote]), "{path}");
        assert_eq!(f.pending().await?, BTreeSet::new());
    }
    Ok(())
}

/// Left with only a job by an older reindex.
async fn known_by_its_job(f: &Fx, upstream: &Upstream, kb: Uuid) -> TestResult<Uuid> {
    let doc = ready(f, upstream, kb).await?;
    let sql = "UPDATE kb_documents SET external_doc_id = NULL WHERE id = $1";
    f.sql(sql, doc).await?;
    Ok(doc)
}

#[tokio::test]
async fn a_copy_known_only_by_its_job_outlives_a_reindex_that_fails() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let doc = known_by_its_job(&f, &upstream, kb).await?;
    upstream.job("rkb_job_2", "failed", Some("No text found."))?;
    let pending = f.reindex(kb, doc).await?;
    assert_eq!(text_at(&pending, "/externalDocId")?, "rkb_doc_1");
    f.poll(kb, "rkb_job_2").await?;
    f.drain().await?;
    assert_eq!(deletes(&upstream.calls()?), set(&["rkb_doc_2"]));
    let now = f.document(kb, doc).await?;
    assert_eq!(text_at(&now, "/status")?, "ready");
    assert_eq!(text_at(&now, "/externalDocId")?, "rkb_doc_1");

    // One that works puts the new copy in its place.
    f.reindex(kb, doc).await?;
    f.poll(kb, "rkb_job_3").await?;
    f.drain().await?;
    assert_eq!(deletes(&upstream.calls()?), set(&["rkb_doc_1"]));
    let now = f.document(kb, doc).await?;
    assert_eq!(text_at(&now, "/externalDocId")?, "rkb_doc_3");
    Ok(())
}

#[tokio::test]
async fn a_copy_that_cannot_be_looked_up_is_not_reindexed() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let doc = known_by_its_job(&f, &upstream, kb).await?;
    let before = f.document(kb, doc).await?;
    let path = format!("/v1/kb/{kb}/documents/{doc}/reindex");
    let retry = (RETRY.to_owned(), 404);
    for code in [500, 503] {
        let lookup = ("GET /v1/jobs/rkb_job_1".to_owned(), code);
        upstream.set(|state| state.fail = vec![lookup, retry.clone()])?;
        f.refused(&f.app, &path, None, 502).await?;
        assert_eq!(f.document(kb, doc).await?, before);
        assert_eq!(f.pending().await?, BTreeSet::new());
        assert_eq!(upstream.calls()?, ["GET /v1/jobs/rkb_job_1"]);
    }
    // A job that the service has forgotten has no copy to keep, and none to delete.
    let lookup = ("GET /v1/jobs/rkb_job_1".to_owned(), 404);
    upstream.set(|state| state.fail = vec![lookup, retry.clone()])?;
    let again = f.reindex(kb, doc).await?;
    assert_eq!(text_at(&again, "/externalDocId")?, "rkb_doc_2");
    f.poll(kb, "rkb_job_2").await?;
    f.drain().await?;
    assert_eq!(deletes(&upstream.calls()?), BTreeSet::new());
    assert_eq!(f.pending().await?, BTreeSet::new());
    Ok(())
}

// ---------------------------------------------------------------------------
// Runs
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_late_running_answer_does_not_undo_an_end() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    for (number, end) in [(1, "ready"), (2, "failed")] {
        let doc = id(&f.doc(kb, "One", "First text.", &[]).await?)?;
        let job = format!("rkb_job_{number}");
        upstream.job(&job, "running", None)?;
        upstream.set(|state| state.hold = Some(format!("GET /v1/jobs/{job}")))?;
        let settle = async {
            upstream.held(1).await?;
            // What the worker stored while this answer was on its way.
            let sql = format!(
                "UPDATE kb_documents SET status = '{end}', error_message = 'Stored.' WHERE id = $1"
            );
            f.sql(&sql, doc).await?;
            upstream.release(1)
        };
        let (polled, settled) = tokio::join!(f.poll(kb, &job), settle);
        settled?;
        assert_eq!(text_at(&polled?, "/documentStatus")?, end);
        let now = f.document(kb, doc).await?;
        assert_eq!(text_at(&now, "/status")?, end);
        assert_eq!(text_at(&now, "/errorMessage")?, "Stored.");
    }
    Ok(())
}

#[tokio::test]
async fn what_the_service_said_is_kept_from_whoever_lost_the_document_meanwhile() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    f.share(kb, &f.member, "edit").await?;
    let unit = f.unit().await?;
    let acl = [format!("group:{unit}"), f.owner.principal()];
    let mut number = 0;
    for (route, held, replace) in [
        ("poll", "GET /v1/jobs", false),
        ("retry", "POST /v1/jobs", false),
        ("reindex", "POST /v1/jobs", false),
        ("reindex", "POST /v1/documents", true),
    ] {
        for leaves in [true, false] {
            f.join(unit, &f.member).await?;
            let doc = id(&f.doc(kb, "Plan", "Secret plan.", &acl).await?)?;
            number += 1;
            let (method, path) = match route {
                "poll" => (Method::GET, format!("/v1/kb/{kb}/jobs/rkb_job_{number}")),
                "retry" => (
                    Method::POST,
                    format!("/v1/kb/{kb}/jobs/rkb_job_{number}/retry"),
                ),
                _ => (Method::POST, format!("/v1/kb/{kb}/documents/{doc}/reindex")),
            };
            if replace {
                number += 1;
            }
            let before = f.document(kb, doc).await?;
            upstream.set(|state| {
                state.fail = if replace {
                    vec![(RETRY.to_owned(), 404)]
                } else {
                    Vec::new()
                };
                state.hold = Some(held.to_owned());
            })?;
            let ask = call(&f.app, method, &path, &f.member.token, None);
            let interrupt = async {
                upstream.held(1).await?;
                if leaves {
                    f.leave(unit, &f.member).await?;
                }
                upstream.release(1)
            };
            let (asked, interrupted) = tokio::join!(ask, interrupt);
            interrupted?;
            let status = asked?.status().as_u16();
            assert_eq!(status, if leaves { 404 } else { 200 }, "{held} {route}");
            let now = f.document(kb, doc).await?;
            assert_eq!(now == before, leaves, "{held} {route}: {now}");
            if !leaves {
                f.leave(unit, &f.member).await?;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// A base whose service is not configured
// ---------------------------------------------------------------------------

#[tokio::test]
async fn without_its_service_a_remote_base_never_says_ready() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let app = f.without_service();
    let (paste, upload) = (
        format!("/v1/kb/{kb}/documents"),
        format!("/v1/kb/{kb}/upload"),
    );
    let file =
        |bytes: &[u8]| Some(json!({ "filename": "file.txt", "dataBase64": BASE64.encode(bytes) }));
    let text = Some(json!({ "title": "Note", "contentText": "Kept note." }));
    let mut stored = Vec::new();
    for (path, body, kept) in [
        (&paste, text, "Kept note."),
        (&upload, file(b"Kept file."), "Kept file."),
    ] {
        let doc = f.refused(&app, path, body, 201).await?;
        assert_eq!(text_at(&doc, "/status")?, "failed", "{path}");
        assert!(!text_at(&doc, "/errorMessage")?.is_empty());
        assert_eq!(text_at(&doc, "/contentText")?, kept);
        stored.push(id(&doc)?);
    }
    for bytes in [vec![0xff, 0xfe, 0x00], vec![b'x'; 120_001]] {
        f.refused(&app, &upload, file(&bytes), 503).await?;
    }
    let sync = format!("{}/sync", feed(&f, kb).await?);
    let run = f
        .refused(&app, &sync, Some(items(&["Kept item."])), 200)
        .await?;
    assert_eq!(tally(&run)?, (vec![0, 0, 1], "failed".to_owned()));
    let documents = f.documents(kb).await?;
    assert_eq!(documents.len(), 3, "{documents:?}");
    for doc in &documents {
        assert_eq!(text_at(doc, "/status")?, "failed");
    }
    for doc in &stored {
        let path = format!("/v1/kb/{kb}/documents/{doc}/reindex");
        f.refused(&app, &path, None, 503).await?;
        let now = f.document(kb, *doc).await?;
        assert_eq!(text_at(&now, "/status")?, "failed");
    }
    // Once the service is there, the kept text is all it takes.
    upstream.calls()?;
    let doc = *stored.first().ok_or("nothing stored")?;
    let again = f.reindex(kb, doc).await?;
    assert_eq!(text_at(&again, "/externalDocId")?, "rkb_doc_1");
    let mut uploads = Vec::new();
    upstream.set(|state| uploads = std::mem::take(&mut state.uploads))?;
    assert!(uploads.iter().all(|sent| sent.contains("Kept note.")));

    // A base that was always local is searched here, whatever is configured.
    let local = f.refused(&app, "/v1/kb", Some(json!({ "name": "Here" })), 201);
    let local = id(&local.await?)?;
    for app in [&app, &f.app] {
        let body = Some(json!({ "title": "Note", "contentText": "A note." }));
        let path = format!("/v1/kb/{local}/documents");
        let doc = f.refused(app, &path, body, 201).await?;
        assert_eq!(text_at(&doc, "/status")?, "ready");
        let path = format!("/v1/kb/{local}/documents/{}/reindex", id(&doc)?);
        let again = f.refused(app, &path, None, 200).await?;
        assert_eq!(text_at(&again, "/status")?, "ready");
        assert_eq!(at(&again, "/externalDocId")?, &Value::Null);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// What is kept of a file
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_whole_text_is_told_from_a_cut_one() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    // The last one is from before this was noted, so nobody can say whether it was cut.
    for (length, noted, whole) in [
        (119_999, true, true),
        (120_000, true, true),
        (120_001, true, false),
        (119_999, false, true),
        (120_000, false, false),
    ] {
        let doc = id(&f.doc(kb, "Long", &"x".repeat(length), &[]).await?)?;
        if !noted {
            let sql = "UPDATE kb_documents SET is_text_complete = NULL WHERE id = $1";
            f.sql(sql, doc).await?;
        }
        upstream.set(|state| state.fail = vec![(RETRY.to_owned(), 404)])?;
        let path = format!("/v1/kb/{kb}/documents/{doc}/reindex");
        let status = if whole { 200 } else { 409 };
        f.refused(&f.app, &path, None, status).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Feeds
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_item_whose_document_failed_is_indexed_by_the_next_push() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let sync = format!("{}/sync", feed(&f, kb).await?);
    let push = async || -> TestResult<(Vec<i64>, String)> {
        let body = Some(items(&["One."]));
        tally(&f.ok(&f.owner, Method::POST, &sync, body).await?)
    };
    let indexed = (vec![1, 0, 0], "completed".to_owned());
    let known = (vec![0, 1, 0], "completed".to_owned());
    upstream.job("rkb_job_1", "failed", Some("Broke."))?;
    assert_eq!(push().await?, indexed);
    assert_eq!(push().await?, known, "on its way is known");
    f.poll(kb, "rkb_job_1").await?;

    assert_eq!(push().await?, indexed, "failed is not");
    let documents = f.documents(kb).await?;
    let [doc] = documents.as_slice() else {
        return Err(format!("one row for one text: {documents:?}").into());
    };
    assert_eq!(text_at(doc, "/externalDocId")?, "rkb_doc_2");
    f.drain().await?;
    assert_eq!(deletes(&upstream.calls()?), set(&["rkb_doc_1"]));
    f.poll(kb, "rkb_job_2").await?;
    assert_eq!(push().await?, known, "ready is");
    Ok(())
}

#[tokio::test]
async fn a_push_leaves_a_failed_document_that_is_another_one_alone() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let sync = format!("{}/sync", feed(&f, kb).await?);
    upstream.job("rkb_job_1", "failed", Some("Broke."))?;
    // The same text, restricted: taking its place would open it to everyone.
    let acl = [f.owner.principal()];
    let hidden = id(&f.doc(kb, "Mine", "One.", &acl).await?)?;
    f.poll(kb, "rkb_job_1").await?;
    let run = f
        .ok(&f.owner, Method::POST, &sync, Some(items(&["One."])))
        .await?;
    assert_eq!(tally(&run)?.0, [1, 0, 0]);
    assert_eq!(f.documents(kb).await?.len(), 2);
    assert_eq!(text_at(&f.document(kb, hidden).await?, "/title")?, "Mine");

    // A longer file that begins with the text.
    let start = "x".repeat(120_000);
    let longer = id(&f.doc(kb, "Longer", &format!("{start}y"), &[]).await?)?;
    upstream.job("rkb_job_3", "failed", Some("Broke."))?;
    f.poll(kb, "rkb_job_3").await?;
    let run = f
        .ok(&f.owner, Method::POST, &sync, Some(items(&[&start])))
        .await?;
    assert_eq!(tally(&run)?.0, [1, 0, 0]);
    assert_eq!(text_at(&f.document(kb, longer).await?, "/title")?, "Longer");
    Ok(())
}
