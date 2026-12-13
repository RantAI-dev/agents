//! What is deleted, reindexed or synced here also happens in `rantai-kb`, and is only reported as
//! done when it did.
use super::*;

use std::collections::{BTreeMap, BTreeSet};

use agents_worker::kb_deletions::{Pick, drain_tenant};
use agents_worker::kb_ingest::{IngestRun, store_outcome};

pub(super) async fn remote(upstream: &Upstream) -> TestResult<Option<Fx>> {
    Fx::with(Backends {
        upstream: Some(upstream),
        ..Backends::default()
    })
    .await
}

impl Fx {
    /// The same workspace served without a configured `rantai-kb`.
    pub(super) fn without_service(&self) -> Router {
        let state = AppState {
            rantai_kb: None,
            ..self.state.clone()
        };
        build_router_and_openapi(state).0
    }

    pub(super) async fn refused(
        &self,
        app: &Router,
        path: &str,
        body: Option<Value>,
        status: u16,
    ) -> TestResult<Value> {
        let res = call(app, Method::POST, path, &self.owner.token, body).await?;
        let got = res.status().as_u16();
        let text = body_text(res).await?;
        assert_eq!(got, status, "{path}: {text}");
        Ok(serde_json::from_str(&text)?)
    }

    pub(super) async fn sql(&self, sql: &str, id: Uuid) -> TestResult {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner.id))
            .await?;
        let done = sqlx::query(sql).bind(id).execute(tx.conn()).await?;
        assert_eq!(done.rows_affected(), 1, "{sql}");
        tx.commit().await?;
        Ok(())
    }

    /// What is still to be deleted at the service, as `kind:remote id`.
    pub(super) async fn pending(&self) -> TestResult<BTreeSet<String>> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner.id))
            .await?;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT resource_kind || ':' || COALESCE(external_doc_id, external_kb_id) \
             FROM kb_deletion_outbox WHERE completed_at IS NULL",
        )
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(rows.into_iter().collect())
    }

    pub(super) async fn drain(&self) -> TestResult {
        let service = self.state.rantai_kb.as_ref().ok_or("no service")?;
        self.sql_all("UPDATE kb_deletion_outbox SET next_attempt_at = now()")
            .await?;
        drain_tenant(&self.pool, service, self.tenant, Pick::Due).await?;
        Ok(())
    }

    async fn sql_all(&self, sql: &str) -> TestResult {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner.id))
            .await?;
        sqlx::query(sql).execute(tx.conn()).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn document(&self, kb: Uuid, doc: Uuid) -> TestResult<Value> {
        self.get(&self.owner, &format!("/v1/kb/{kb}/documents/{doc}"))
            .await
    }

    async fn collection(&self, kb: Uuid) -> TestResult<String> {
        let listed = self.get(&self.owner, "/v1/kb").await?;
        let found = arr(&listed, "data")?
            .into_iter()
            .find(|row| row.get("id") == Some(&json!(kb)))
            .ok_or("no such base")?;
        Ok(text_at(&found, "/externalKbId")?.to_owned())
    }
}

pub(super) fn set(values: &[&str]) -> BTreeSet<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// The fields of an upload, read off the wire.
fn fields(upload: &str) -> BTreeMap<String, String> {
    upload
        .split("Content-Disposition: form-data; name=\"")
        .skip(1)
        .filter_map(|part| {
            let (name, rest) = part.split_once('"')?;
            let (_, value) = rest.split_once("\r\n\r\n")?;
            let (value, _) = value.split_once("\r\n--")?;
            Some((name.to_owned(), value.to_owned()))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Deletes
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_delete_that_fails_at_the_service_is_queued_and_finished_later() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let collection = f.collection(kb).await?;
    let one = f.doc(kb, "One", "First text.", &[]).await?;
    f.doc(kb, "Two", "Second text.", &[]).await?;
    upstream.set(|state| state.fail = vec![("DELETE".to_owned(), 500)])?;

    let path = format!("/v1/kb/{kb}/documents/{}", id(&one)?);
    f.ok(&f.owner, Method::DELETE, &path, None).await?;
    assert_eq!(f.pending().await?, set(&["document:rkb_doc_1"]));
    let path = format!("/v1/kb/{kb}");
    f.ok(&f.owner, Method::DELETE, &path, None).await?;
    let collection_entry = format!("kb:{collection}");
    let all = set(&[
        "document:rkb_doc_1",
        "document:rkb_doc_2",
        &collection_entry,
    ]);
    assert_eq!(f.pending().await?, all);

    // The base is gone, so nobody can ask for a reconcile; the worker does not have to.
    upstream.calls()?;
    f.drain().await?;
    assert_eq!(f.pending().await?, all);
    upstream.set(|state| state.fail.clear())?;
    f.drain().await?;
    assert_eq!(f.pending().await?, BTreeSet::new());
    Ok(())
}

#[tokio::test]
async fn a_delete_without_a_configured_service_is_queued() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let collection = format!("kb:{}", f.collection(kb).await?);
    let doc = id(&f.doc(kb, "One", "First text.", &[]).await?)?;
    f.doc(kb, "Two", "Second text.", &[]).await?;
    let app = f.without_service();
    let delete = async |path: String| -> TestResult {
        let res = call(&app, Method::DELETE, &path, &f.owner.token, None).await?;
        assert_eq!(res.status(), StatusCode::NO_CONTENT, "{path}");
        Ok(())
    };
    delete(format!("/v1/kb/{kb}/documents/{doc}")).await?;
    assert_eq!(f.pending().await?, set(&["document:rkb_doc_1"]));

    let path = format!("/v1/kb/{kb}/reconcile");
    let report = f.refused(&app, &path, None, 200).await?;
    assert_eq!(
        report,
        json!({ "processed": 0, "succeeded": 0, "remaining": 1 })
    );
    // With the service, the same request finishes it.
    let report = f.ok(&f.owner, Method::POST, &path, None).await?;
    assert_eq!(
        report,
        json!({ "processed": 1, "succeeded": 1, "remaining": 0 })
    );

    delete(format!("/v1/kb/{kb}")).await?;
    let left = set(&["document:rkb_doc_2", &collection]);
    assert_eq!(f.pending().await?, left);

    // What was never at the service has nothing to delete there.
    let local = Fx::local().await?.ok_or("no database")?;
    let kb = local.kb("Local").await?;
    let doc = id(&local.doc(kb, "One", "First text.", &[]).await?)?;
    for path in [
        format!("/v1/kb/{kb}/documents/{doc}"),
        format!("/v1/kb/{kb}"),
    ] {
        local.ok(&local.owner, Method::DELETE, &path, None).await?;
    }
    assert_eq!(local.pending().await?, BTreeSet::new());
    Ok(())
}

#[tokio::test]
async fn a_document_stored_while_its_base_is_deleted_is_queued_too() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.owner.id)).await?;
    sqlx::query(
        "INSERT INTO kb_documents (id, tenant_id, kb_id, title, content_text, external_doc_id) \
         VALUES ($1, $2, $3, 'Late', 'Late text.', 'rkb_doc_late')",
    )
    .bind(Uuid::now_v7())
    .bind(f.tenant.as_uuid())
    .bind(kb)
    .execute(tx.conn())
    .await?;
    upstream.set(|state| state.fail = vec![("DELETE".to_owned(), 500)])?;
    let path = format!("/v1/kb/{kb}");
    let delete = f.ok(&f.owner, Method::DELETE, &path, None);
    let store = async {
        // Until the delete waits for this transaction.
        tokio::time::sleep(Duration::from_millis(400)).await;
        tx.commit().await?;
        TestResult::Ok(())
    };
    let (deleted, stored) = tokio::join!(delete, store);
    stored?;
    deleted?;
    assert!(f.pending().await?.contains("document:rkb_doc_late"));
    Ok(())
}

#[tokio::test]
async fn an_upload_that_cannot_be_stored_takes_its_remote_copy_along() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    f.share(kb, &f.member, "edit").await?;
    let paste = json!({ "title": "Late", "contentText": "Late text." });
    let file = json!({ "filename": "late.txt", "dataBase64": BASE64.encode("Late text.") });
    for (number, (route, body)) in (1..).zip([("documents", paste), ("upload", file)]) {
        upstream.set(|state| state.hold = Some("POST /v1/documents".to_owned()))?;
        let path = format!("/v1/kb/{kb}/{route}");
        let send = call(&f.app, Method::POST, &path, &f.member.token, Some(body));
        let revoke = async {
            upstream.held(1).await?;
            f.unshare(kb, &f.member).await?;
            upstream.release(1)
        };
        let (sent, revoked) = tokio::join!(send, revoke);
        revoked?;
        assert_eq!(sent?.status(), StatusCode::NOT_FOUND, "{route}");
        let remote = format!("DELETE /v1/documents/rkb_doc_{number}");
        assert_eq!(upstream.calls()?.last(), Some(&remote), "{route}");
        f.share(kb, &f.member, "edit").await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Reindex
// ---------------------------------------------------------------------------

pub(super) const RETRY: &str = "POST /v1/jobs";

/// A document with everything that has to survive a reindex.
async fn restricted(f: &Fx, kb: Uuid) -> TestResult<Value> {
    let body = json!({
        "filename": "terms.txt", "title": "Terms", "dataBase64": BASE64.encode("Secret terms."),
        "aclPrincipals": [f.owner.principal()], "docKey": "terms", "version": "v2",
        "effectiveFrom": "2026-01-01T00:00:00.000Z", "effectiveTo": "2027-01-01T00:00:00.000Z",
        "tablePrivacy": "local_only"
    });
    let path = format!("/v1/kb/{kb}/upload");
    f.ok(&f.owner, Method::POST, &path, Some(body)).await
}

#[tokio::test]
async fn a_replaced_document_keeps_its_acl_and_version_and_is_found_again() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    // Mapped to its remote document, and left with only a job by an older reindex.
    for (mapped, old, new) in [(true, 1, 2), (false, 3, 4)] {
        let kb = f.kb("Remote").await?;
        f.share(kb, &f.member, "edit").await?;
        let doc = restricted(&f, kb).await?;
        let doc_id = id(&doc)?;
        if !mapped {
            f.sql(
                "UPDATE kb_documents SET external_doc_id = NULL WHERE id = $1",
                doc_id,
            )
            .await?;
        }
        upstream.set(|state| state.fail = vec![(RETRY.to_owned(), 404)])?;
        let path = format!("/v1/kb/{kb}/documents/{doc_id}/reindex");
        let missing = format!("/v1/kb/{kb}/documents/{}/reindex", Uuid::now_v7());
        f.hidden(&f.member, Method::POST, &path, &missing, None)
            .await?;
        upstream.calls()?;

        let again = f.ok(&f.owner, Method::POST, &path, None).await?;
        let (remote, job) = (format!("rkb_doc_{new}"), format!("rkb_job_{new}"));
        assert_eq!(text_at(&again, "/ingestJobId")?, job);
        assert_eq!(text_at(&again, "/status")?, "indexing");
        // A mapped copy is served until the new one is ready. One that only a job names cannot be.
        let replaced = format!("DELETE /v1/documents/rkb_doc_{old}");
        let served = if mapped {
            format!("rkb_doc_{old}")
        } else {
            remote.clone()
        };
        assert_eq!(text_at(&again, "/externalDocId")?, served);
        assert_eq!(upstream.calls()?.contains(&replaced), !mapped);
        let poll = format!("/v1/kb/{kb}/jobs/{job}");
        f.get(&f.owner, &poll).await?;
        f.drain().await?;
        assert_eq!(upstream.calls()?.contains(&replaced), mapped);
        let now = f.document(kb, doc_id).await?;
        assert_eq!(text_at(&now, "/externalDocId")?, remote);
        assert_eq!(text_at(&now, "/status")?, "ready");

        let mut uploads = Vec::new();
        upstream.set(|state| uploads = std::mem::take(&mut state.uploads))?;
        let sent: Vec<_> = uploads.iter().map(|upload| fields(upload)).collect();
        let first = sent.first().ok_or("no upload")?;
        assert_eq!(sent.last(), Some(first));
        let acl = format!("[\"{}\"]", f.owner.principal());
        for (name, value) in [
            ("aclPrincipals", acl.as_str()),
            ("title", "Terms"),
            ("docKey", "terms"),
            ("version", "v2"),
            ("effectiveFrom", "2026-01-01T00:00:00.000Z"),
            ("effectiveTo", "2027-01-01T00:00:00.000Z"),
            ("tablePrivacy", "local_only"),
            ("externalRef", &doc_id.to_string()),
            ("file", "Secret terms."),
        ] {
            assert_eq!(first.get(name).map(String::as_str), Some(value), "{name}");
        }

        // Found by those who may read it, and by nobody else.
        upstream.set(|state| {
            state.search = json!({ "chunks": [{
                "id": "c", "documentId": remote, "content": "Secret terms.", "page": 1
            }] });
            state.fail.clear();
        })?;
        let body = json!({ "query": "terms", "kbIds": [kb] });
        for (who, count) in [(&f.owner, 1), (&f.member, 0)] {
            let found = f
                .ok(who, Method::POST, "/v1/kb/search", Some(body.clone()))
                .await?;
            assert_eq!(arr(&found, "hits")?.len(), count, "{found}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_document_the_service_holds_is_run_again_in_place() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let doc = id(&f.doc(kb, "One", "First text.", &[]).await?)?;
    f.sql(
        "UPDATE kb_documents SET status = 'failed', error_message = 'Broke.' WHERE id = $1",
        doc,
    )
    .await?;
    upstream.calls()?;
    let path = format!("/v1/kb/{kb}/documents/{doc}/reindex");
    let again = f.ok(&f.owner, Method::POST, &path, None).await?;
    assert_eq!(upstream.calls()?, ["POST /v1/jobs/rkb_job_1/retry"]);
    assert_eq!(text_at(&again, "/externalDocId")?, "rkb_doc_1");
    assert_eq!(text_at(&again, "/ingestJobId")?, "rkb_job_again");
    assert_eq!(text_at(&again, "/status")?, "indexing");
    assert_eq!(at(&again, "/errorMessage")?, &Value::Null);
    Ok(())
}

/// The document as it was: a refusal may change nothing.
async fn assert_unchanged(f: &Fx, kb: Uuid, before: &Value) -> TestResult {
    assert_eq!(f.document(kb, id(before)?).await?, *before);
    Ok(())
}

#[tokio::test]
async fn a_document_without_its_text_is_not_reindexed() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let kb = f.kb("Local").await?;
    let upload = async |f: &Fx, kb: Uuid, name: &str, bytes: &[u8]| -> TestResult<Value> {
        let body = json!({ "filename": name, "dataBase64": BASE64.encode(bytes) });
        let path = format!("/v1/kb/{kb}/upload");
        let doc = f.ok(&f.owner, Method::POST, &path, Some(body)).await?;
        f.document(kb, id(&doc)?).await
    };
    let broken = upload(&f, kb, "broken.pdf", b"%PDF-1.4 not really").await?;
    assert_eq!(text_at(&broken, "/status")?, "failed");
    assert!(!text_at(&broken, "/errorMessage")?.is_empty());
    let path = |kb: Uuid, doc: &Value| -> TestResult<String> {
        Ok(format!("/v1/kb/{kb}/documents/{}/reindex", id(doc)?))
    };
    let refusal = f.refused(&f.app, &path(kb, &broken)?, None, 409).await?;
    assert!(text_at(&refusal, "/error/message")?.contains("Upload the file again"));
    assert_unchanged(&f, kb, &broken).await?;

    let readable = upload(&f, kb, "notes.txt", b"Notes.").await?;
    f.sql(
        "UPDATE kb_documents SET status = 'failed', error_message = 'Broke.' WHERE id = $1",
        id(&readable)?,
    )
    .await?;
    let again = f
        .ok(&f.owner, Method::POST, &path(kb, &readable)?, None)
        .await?;
    assert_eq!(text_at(&again, "/status")?, "ready");
    assert_eq!(at(&again, "/errorMessage")?, &Value::Null);

    // With the service, what is kept here may be nothing, or only the beginning of a file.
    let upstream = Upstream::spawn().await?;
    let f = remote(&upstream).await?.ok_or("no database")?;
    let kb = f.kb("Remote").await?;
    for (bytes, whole) in [
        (vec![0xff, 0xfe, 0x00], false),
        ("long ".repeat(24_001).into_bytes(), false),
        ("long ".repeat(23_999).into_bytes(), true),
    ] {
        let doc = upload(&f, kb, "file.txt", &bytes).await?;
        upstream.set(|state| state.fail = vec![(RETRY.to_owned(), 404)])?;
        upstream.calls()?;
        let path = path(kb, &doc)?;
        if whole {
            f.ok(&f.owner, Method::POST, &path, None).await?;
        } else {
            f.refused(&f.app, &path, None, 409).await?;
            assert_unchanged(&f, kb, &doc).await?;
            assert_eq!(upstream.calls()?.len(), 1, "only the retry");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_reindex_the_service_cannot_do_changes_nothing() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let doc = id(&f.doc(kb, "One", "First text.", &[]).await?)?;
    let before = f.document(kb, doc).await?;
    let path = format!("/v1/kb/{kb}/documents/{doc}/reindex");
    for fail in [
        vec![(RETRY.to_owned(), 500)],
        vec![
            (RETRY.to_owned(), 404),
            ("POST /v1/documents".to_owned(), 500),
        ],
    ] {
        upstream.set(|state| state.fail = fail)?;
        f.refused(&f.app, &path, None, 502).await?;
        assert_unchanged(&f, kb, &before).await?;
    }
    let app = f.without_service();
    f.refused(&app, &path, None, 503).await?;
    assert_unchanged(&f, kb, &before).await?;
    assert_eq!(f.pending().await?, BTreeSet::new());
    Ok(())
}

#[tokio::test]
async fn of_two_reindexes_at_once_one_wins_and_no_copy_is_left_over() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let doc = id(&f.doc(kb, "One", "First text.", &[]).await?)?;
    upstream.set(|state| {
        state.fail = vec![(RETRY.to_owned(), 404)];
        state.hold = Some("POST /v1/documents".to_owned());
        state.calls.clear();
    })?;
    let path = format!("/v1/kb/{kb}/documents/{doc}/reindex");
    let reindex = || call(&f.app, Method::POST, &path, &f.owner.token, None);
    let both = async {
        upstream.held(2).await?;
        upstream.release(2)
    };
    let (a, b, released) = tokio::join!(reindex(), reindex(), both);
    released?;
    let mut statuses = [a?.status().as_u16(), b?.status().as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 409]);

    let kept = f.document(kb, doc).await?;
    let job = text_at(&kept, "/ingestJobId")?.to_owned();
    f.get(&f.owner, &format!("/v1/kb/{kb}/jobs/{job}")).await?;
    f.drain().await?;
    let kept = f.document(kb, doc).await?;
    let kept = text_at(&kept, "/externalDocId")?;
    assert_eq!(kept, job.replace("job", "doc"));
    let deleted: BTreeSet<String> = upstream
        .calls()?
        .iter()
        .filter_map(|call| call.strip_prefix("DELETE /v1/documents/"))
        .map(str::to_owned)
        .collect();
    let mut expected = set(&["rkb_doc_1", "rkb_doc_2", "rkb_doc_3"]);
    assert!(expected.remove(kept), "{kept}");
    assert_eq!(deleted, expected);
    assert_eq!(f.pending().await?, BTreeSet::new());
    Ok(())
}

#[tokio::test]
async fn a_late_answer_about_an_old_job_is_not_stored() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    for (suffix, method, stored, status) in [
        ("", Method::GET, "ready", 404),
        ("/retry", Method::POST, "indexing", 409),
    ] {
        let doc = f.doc(kb, "One", "First text.", &[]).await?;
        let doc_id = id(&doc)?;
        let job = text_at(&doc, "/ingestJobId")?;
        let path = format!("/v1/kb/{kb}/jobs/{job}{suffix}");
        upstream.set(|state| state.hold = Some(format!("{method} /v1/jobs/{job}")))?;
        let ask = call(&f.app, method.clone(), &path, &f.owner.token, None);
        let reindex = async {
            upstream.held(1).await?;
            // The same job, started again.
            f.sql(
                "UPDATE kb_documents SET ingest_started_at = clock_timestamp() WHERE id = $1",
                doc_id,
            )
            .await?;
            upstream.release(1)
        };
        let (asked, reindexed) = tokio::join!(ask, reindex);
        reindexed?;
        assert_eq!(asked?.status().as_u16(), status, "{method}");
        let now = f.document(kb, doc_id).await?;
        assert_eq!(text_at(&now, "/status")?, "indexing", "{method}");
        assert_eq!(text_at(&now, "/ingestJobId")?, job, "{method}");

        f.ok(&f.owner, method.clone(), &path, None).await?;
        let now = f.document(kb, doc_id).await?;
        assert_eq!(text_at(&now, "/status")?, stored, "{method}");
    }
    Ok(())
}

#[tokio::test]
async fn an_answer_is_stored_for_its_own_run_and_tenant_only() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let (Some(f), Some(other)) = (remote(&upstream).await?, remote(&upstream).await?) else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let doc = f.doc(kb, "One", "First text.", &[]).await?;
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.owner.id)).await?;
    let run: IngestRun = sqlx::query_as(
        "SELECT id, ingest_job_id, ingest_started_at FROM kb_documents WHERE id = $1",
    )
    .bind(id(&doc)?)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    let outcome = agents_kb::IngestOutcome::new("succeeded", None);
    for (tenant, run, expected) in [
        (other.tenant, run.clone(), false),
        (
            f.tenant,
            IngestRun {
                job_id: Some("rkb_job_other".to_owned()),
                ..run.clone()
            },
            false,
        ),
        (f.tenant, run, true),
    ] {
        let mut tx = f.pool.begin_tenant(tenant, None).await?;
        assert_eq!(store_outcome(&mut tx, &run, &outcome).await?, expected);
        tx.commit().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Connectors
// ---------------------------------------------------------------------------

/// `(field, code)` of every field error.
fn field_errors(answer: &Value) -> TestResult<Vec<(String, String)>> {
    arr(at(answer, "/error")?, "errors")?
        .iter()
        .map(|error| {
            let text = |key| -> TestResult<String> { Ok(text_at(error, key)?.to_owned()) };
            Ok((text("/field")?, text("/code")?))
        })
        .collect()
}

fn one_error(field: &str, code: &str) -> Vec<(String, String)> {
    vec![(field.to_owned(), code.to_owned())]
}

pub(super) async fn feed(f: &Fx, kb: Uuid) -> TestResult<String> {
    let path = format!("/v1/kb/{kb}/connectors");
    let body = json!({ "kind": "webhook_feed", "name": "Feed" });
    let created = f.ok(&f.owner, Method::POST, &path, Some(body)).await?;
    Ok(format!("{path}/{}", id(&created)?))
}

#[tokio::test]
async fn what_would_need_a_crawler_or_a_schedule_is_refused() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let kb = f.kb("Local").await?;
    let path = format!("/v1/kb/{kb}/connectors");
    for kind in ["url_crawl", "s3_bucket", "git_repo"] {
        let body = json!({ "kind": kind, "name": "Source", "scheduleCron": " " });
        let refusal = f.refused(&f.app, &path, Some(body), 400).await?;
        let expected = one_error("/kind", "crawling_not_available");
        assert_eq!(field_errors(&refusal)?, expected);
    }
    let body = json!({ "kind": "webhook_feed", "name": "Feed", "scheduleCron": "0 * * * *" });
    let refusal = f.refused(&f.app, &path, Some(body), 400).await?;
    let expected = one_error("/scheduleCron", "schedule_not_available");
    assert_eq!(field_errors(&refusal)?, expected);
    assert_eq!(at(&f.get(&f.owner, &path).await?, "/data")?, &json!([]));

    // One from before can be read, fed and deleted, but not told to fetch.
    let connector = feed(&f, kb).await?;
    let connector_id: Uuid = connector.rsplit('/').next().unwrap_or_default().parse()?;
    f.sql(
        "UPDATE kb_connectors SET kind = 'url_crawl', schedule_cron = '0 * * * *' WHERE id = $1",
        connector_id,
    )
    .await?;
    let sync = format!("{connector}/sync");
    for body in [
        json!({}),
        json!({ "items": [] }),
        json!({ "idempotencyKey": "k" }),
    ] {
        let refusal = f.refused(&f.app, &sync, Some(body), 400).await?;
        let expected = one_error("/items", "items_required");
        assert_eq!(field_errors(&refusal)?, expected);
    }
    let shown = async |pointer: &str| -> TestResult<Value> {
        Ok(at(&f.get(&f.owner, &path).await?, pointer)?.clone())
    };
    let runs = format!("{connector}/runs");
    assert_eq!(at(&f.get(&f.owner, &runs).await?, "/data")?, &json!([]));
    assert_eq!(shown("/data/0/lastSyncAt").await?, Value::Null);
    assert_eq!(shown("/data/0/scheduleCron").await?, json!("0 * * * *"));

    let items = json!({ "idempotencyKey": "k", "items": [{ "title": "A", "contentText": "a" }] });
    let run = f.ok(&f.owner, Method::POST, &sync, Some(items)).await?;
    assert_eq!(text_at(&run, "/status")?, "completed");
    assert!(shown("/data/0/lastSyncAt").await?.is_string());
    f.ok(&f.owner, Method::DELETE, &connector, None).await?;
    assert_eq!(shown("/data").await?, json!([]));
    Ok(())
}

pub(super) fn items(texts: &[&str]) -> Value {
    let items: Vec<Value> = texts
        .iter()
        .map(|text| json!({ "title": "Item", "contentText": text }))
        .collect();
    json!({ "items": items })
}

/// `[indexed, deduped, failed]` and the status of a run.
pub(super) fn tally(run: &Value) -> TestResult<(Vec<i64>, String)> {
    let counts = ["/itemsIndexed", "/itemsDeduped", "/itemsFailed"]
        .iter()
        .map(|pointer| Ok(at(run, pointer)?.as_i64().unwrap_or(-1)))
        .collect::<TestResult<Vec<i64>>>()?;
    Ok((counts, text_at(run, "/status")?.to_owned()))
}

#[tokio::test]
async fn pushed_items_are_indexed_at_the_service_and_the_run_says_how_it_went() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let connector = feed(&f, kb).await?;
    let sync = format!("{connector}/sync");
    let push = async |texts: &[&str]| -> TestResult<(Vec<i64>, String)> {
        tally(
            &f.ok(&f.owner, Method::POST, &sync, Some(items(texts)))
                .await?,
        )
    };
    let last_sync = async || -> TestResult<Value> {
        let listed = f.get(&f.owner, &format!("/v1/kb/{kb}/connectors")).await?;
        Ok(at(&listed, "/data/0/lastSyncAt")?.clone())
    };
    let documents = async || -> TestResult<Vec<Value>> {
        let listed = f.get(&f.owner, &format!("/v1/kb/{kb}/documents")).await?;
        arr(&listed, "data")
    };

    // Nothing arrives: the copies share the fate of the first, and no row pretends otherwise.
    upstream.set(|state| state.fail = vec![("POST /v1/documents".to_owned(), 500)])?;
    let failed = push(&["One.", "One.", "Two."]).await?;
    assert_eq!(failed, (vec![0, 0, 3], "failed".to_owned()));
    assert_eq!(last_sync().await?, Value::Null);
    assert_eq!(documents().await?, Vec::<Value>::new());

    // The same items again are not "known" now.
    upstream.set(|state| state.fail.clear())?;
    let partial = push(&["One.", "One.", "Two.", " "]).await?;
    assert_eq!(partial, (vec![2, 1, 1], "partial".to_owned()));
    assert!(last_sync().await?.is_string());
    let stored = documents().await?;
    assert_eq!(stored.len(), 2);
    for doc in &stored {
        assert_eq!(text_at(doc, "/status")?, "indexing");
        assert!(text_at(doc, "/externalDocId")?.starts_with("rkb_doc_"));
        assert!(text_at(doc, "/ingestJobId")?.starts_with("rkb_job_"));
    }
    let many: Vec<String> = (0..9).map(|number| format!("Text {number}.")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let done = push(&[&many[..], &["One."]].concat()).await?;
    assert_eq!(done, (vec![9, 1, 0], "completed".to_owned()));
    Ok(())
}

#[tokio::test]
async fn a_sync_runs_once_and_to_its_end() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let connector = feed(&f, kb).await?;
    let (sync, runs) = (format!("{connector}/sync"), format!("{connector}/runs"));
    let mut body = items(&["One.", "Two."]);
    body.as_object_mut()
        .ok_or("no object")?
        .insert("idempotencyKey".to_owned(), json!("key"));

    // Two callers with one key, of whom the first hangs up while the service is busy.
    upstream.set(|state| state.hold = Some("POST /v1/documents".to_owned()))?;
    let push = || {
        call(
            &f.app,
            Method::POST,
            &sync,
            &f.owner.token,
            Some(body.clone()),
        )
    };
    tokio::select! {
        answer = push() => return Err(format!("answered early: {}", answer?.status()).into()),
        held = upstream.held(2) => held?,
    }
    let replay: Value = body_json(push().await?).await?;
    assert_eq!(text_at(&replay, "/status")?, "running");
    upstream.release(2)?;
    let finished = async {
        loop {
            let listed = arr(&f.get(&f.owner, &runs).await?, "data")?;
            let run = listed.first().ok_or("no run")?;
            if text_at(run, "/status")? != "running" {
                assert_eq!(listed.len(), 1);
                assert_eq!(run.get("id"), replay.get("id"));
                return tally(run);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let run = tokio::time::timeout(LONG, finished).await??;
    assert_eq!(run, (vec![2, 0, 0], "completed".to_owned()));
    let mut uploads = 0;
    upstream.set(|state| uploads = state.uploads.len())?;
    assert_eq!(uploads, 2);

    // A run whose server died is closed; one that may still be working is not.
    for (age, status) in [("50 minutes", "running"), ("70 minutes", "failed")] {
        f.sql_all(&format!(
            "UPDATE kb_sync_runs SET status = 'running', finished_at = NULL, \
                    started_at = now() - interval '{age}'"
        ))
        .await?;
        let listed = f.get(&f.owner, &runs).await?;
        assert_eq!(text_at(&listed, "/data/0/status")?, status);
    }
    Ok(())
}

#[tokio::test]
async fn two_syncs_with_one_key_index_every_item_once() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let sync = format!("{}/sync", feed(&f, kb).await?);
    let body = json!({
        "idempotencyKey": "key", "items": [{ "title": "One", "contentText": "One." }]
    });
    let push = || f.ok(&f.owner, Method::POST, &sync, Some(body.clone()));
    let (a, b, c) = tokio::join!(push(), push(), push());
    let (a, b, c) = (a?, b?, c?);
    assert_eq!((a.get("id"), a.get("id")), (b.get("id"), c.get("id")));
    let mut uploads = 0;
    upstream.set(|state| uploads = state.uploads.len())?;
    assert_eq!(uploads, 1);
    Ok(())
}
