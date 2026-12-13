//! A push replaces the failed try of the very item it brings, and nothing else that has the same
//! text; and one text that arrives twice at the same time is kept once.
use super::replacement::deletes;
use super::sync::{feed, remote, set, tally};
use super::*;

use std::collections::BTreeSet;

fn item(key: Option<&str>, version: Option<&str>) -> Value {
    json!({ "items": [{
        "title": "Terms", "contentText": "Same terms.", "docKey": key, "docVersion": version
    }] })
}

/// `key/version/status` of every document of the base, in a fixed order.
async fn documents(f: &Fx, kb: Uuid) -> TestResult<Vec<String>> {
    let mut found = Vec::new();
    for doc in f.documents(kb).await? {
        let field = |name: &str| {
            let value = doc.get(name).and_then(Value::as_str);
            value.unwrap_or("-").to_owned()
        };
        found.push([field("docKey"), field("docVersion"), field("status")].join("/"));
    }
    found.sort();
    Ok(found)
}

#[tokio::test]
async fn a_push_replaces_only_the_failed_try_of_its_own_item() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let feeds = [feed(&f, kb).await?, feed(&f, kb).await?];
    let [first, second] = feeds.map(|feed| format!("{feed}/sync"));
    let push = async |sync: &str, body: Value| -> TestResult {
        let run = f.ok(&f.owner, Method::POST, sync, Some(body)).await?;
        assert_eq!(tally(&run)?.0, [1, 0, 0]);
        Ok(())
    };
    let fails = async |number: usize| -> TestResult {
        f.poll(kb, &format!("rkb_job_{number}")).await?;
        Ok(())
    };
    for number in 1..=7 {
        upstream.job(&format!("rkb_job_{number}"), "failed", Some("Broke."))?;
    }

    // The same text, uploaded by a person with version data of its own, and pasted without any.
    let body = json!({
        "filename": "terms.txt", "dataBase64": BASE64.encode("Same terms."), "docKey": "a",
        "version": "1", "effectiveFrom": "2026-01-01T00:00:00.000Z"
    });
    let upload = format!("/v1/kb/{kb}/upload");
    f.ok(&f.owner, Method::POST, &upload, Some(body)).await?;
    fails(1).await?;
    let body = json!({ "title": "Terms", "contentText": "Same terms." });
    let paste = format!("/v1/kb/{kb}/documents");
    f.ok(&f.owner, Method::POST, &paste, Some(body)).await?;
    fails(2).await?;

    let mut expected = vec!["-/-/failed", "a/1/failed"];
    for (number, sync, key, version, row) in [
        (3, &first, Some("a"), Some("1"), "a/1/failed"),
        (4, &first, Some("a"), Some("2"), "a/2/failed"),
        (5, &first, Some("b"), Some("1"), "b/1/failed"),
        (6, &first, None, None, "-/-/failed"),
        // Another source has its own documents.
        (7, &second, Some("a"), Some("1"), "a/1/failed"),
    ] {
        push(sync, item(key, version)).await?;
        fails(number).await?;
        expected.push(row);
        expected.sort_unstable();
        assert_eq!(documents(&f, kb).await?, expected, "push {number}");
    }
    f.drain().await?;
    assert_eq!(deletes(&upstream.calls()?), BTreeSet::new());

    // The next try of one of them.
    push(&first, item(Some("a"), Some("1"))).await?;
    assert_eq!(
        documents(&f, kb).await?,
        [
            "-/-/failed",
            "-/-/failed",
            "a/1/failed",
            "a/1/failed",
            "a/1/indexing",
            "a/2/failed",
            "b/1/failed"
        ]
    );
    f.drain().await?;
    assert_eq!(deletes(&upstream.calls()?), set(&["rkb_doc_3"]));
    Ok(())
}

#[tokio::test]
async fn a_failed_try_that_was_closed_to_others_is_not_replaced_by_an_open_one() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    for (job, is_closed, left) in [("rkb_job_1", true, 2), ("rkb_job_3", false, 1)] {
        let kb = f.kb("Remote").await?;
        let sync = format!("{}/sync", feed(&f, kb).await?);
        let push = || f.ok(&f.owner, Method::POST, &sync, Some(item(None, None)));
        upstream.job(job, "failed", Some("Broke."))?;
        push().await?;
        f.poll(kb, job).await?;
        assert_eq!(documents(&f, kb).await?, ["-/-/failed"]);
        if is_closed {
            let acl = f.owner.principal();
            let sql =
                format!("UPDATE kb_documents SET acl_principals = ARRAY['{acl}'] WHERE kb_id = $1");
            f.sql(&sql, kb).await?;
        }
        push().await?;
        assert_eq!(documents(&f, kb).await?.len(), left, "{is_closed}");
    }
    Ok(())
}

#[tokio::test]
async fn of_two_pushes_of_a_failed_text_at_once_one_is_kept() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    let kb = f.kb("Remote").await?;
    let sync = format!("{}/sync", feed(&f, kb).await?);
    let body = |key: &str| {
        // The second item shares the fate of the first.
        let item = json!({ "title": "One", "contentText": "One." });
        json!({ "idempotencyKey": key, "items": [item, item] })
    };
    let push = |key: &str| f.ok(&f.owner, Method::POST, &sync, Some(body(key)));
    upstream.job("rkb_job_1", "failed", Some("Broke."))?;
    push("before").await?;
    f.poll(kb, "rkb_job_1").await?;
    upstream.calls()?;

    // Both have looked for the text before either has stored it.
    upstream.set(|state| state.hold = Some("POST /v1/documents".to_owned()))?;
    let meet = async {
        upstream.held(2).await?;
        upstream.release(2)
    };
    let (a, b, met) = tokio::join!(push("a"), push("b"), meet);
    met?;
    let mut runs = [tally(&a?)?, tally(&b?)?];
    runs.sort();
    let done = |counts: [i64; 3]| (counts.to_vec(), "completed".to_owned());
    assert_eq!(runs, [done([0, 2, 0]), done([1, 1, 0])]);

    let documents = f.documents(kb).await?;
    let [kept] = documents.as_slice() else {
        return Err(format!("one row for one text: {documents:?}").into());
    };
    let kept = text_at(kept, "/externalDocId")?;
    f.drain().await?;
    let mut gone = set(&["rkb_doc_1", "rkb_doc_2", "rkb_doc_3"]);
    assert!(gone.remove(kept), "{kept}");
    assert_eq!(deletes(&upstream.calls()?), gone);
    assert_eq!(f.pending().await?, BTreeSet::new());
    Ok(())
}
