//! The file a document was made from: for those who may read it, whole or as an error, and never as a
//! page of our own origin.
use super::*;

use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::Body;
use futures_core::Stream;

const PDF: &[u8] = b"%PDF-1.7\n\0\xff\xfe binary \r\n%%EOF";
const MIB: usize = 1024 * 1024;

/// `left` chunks of `size` bytes, and then an error or the end.
struct Chunks {
    left: usize,
    size: usize,
    breaks: bool,
}

impl Stream for Chunks {
    type Item = std::io::Result<Vec<u8>>;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.left > 0 {
            self.left -= 1;
            return Poll::Ready(Some(Ok(vec![b'x'; self.size])));
        }
        Poll::Ready(self.breaks.then(|| Err(std::io::Error::other("gone"))))
    }
}

fn chunked(left: usize, size: usize, breaks: bool) -> Response {
    Body::from_stream(Chunks { left, size, breaks }).into_response()
}

/// The service has the content type wrong on purpose: nothing may depend on it.
fn whole() -> Response {
    let headers = [
        (header::CONTENT_TYPE, "text/html"),
        (header::CONTENT_DISPOSITION, "inline; filename=\"theirs\""),
    ];
    (headers, PDF).into_response()
}

async fn remote() -> TestResult<Option<(Upstream, Fx)>> {
    let upstream = Upstream::spawn().await?;
    upstream.set(|state| state.raw = Some(whole))?;
    let fixture = Fx::with(Backends {
        upstream: Some(&upstream),
        ..Backends::default()
    })
    .await?;
    Ok(fixture.map(|f| (upstream, f)))
}

async fn uploaded(f: &Fx, kb: Uuid, filename: &str, acl: &[String]) -> TestResult<Value> {
    let body = json!({
        "filename": filename, "dataBase64": BASE64.encode(PDF), "aclPrincipals": acl
    });
    let path = format!("/v1/kb/{kb}/upload");
    f.ok(&f.owner, Method::POST, &path, Some(body)).await
}

fn file(kb: Uuid, doc: Uuid) -> String {
    format!("/v1/kb/{kb}/documents/{doc}/file")
}

async fn open(f: &Fx, who: &Person, path: &str) -> TestResult<Response> {
    call(&f.app, Method::GET, path, &who.token, None).await
}

fn header_of<'a>(res: &'a Response, name: &str) -> &'a str {
    let value = res.headers().get(name);
    value.and_then(|value| value.to_str().ok()).unwrap_or("")
}

async fn bytes(res: Response) -> TestResult<Vec<u8>> {
    Ok(axum::body::to_bytes(res.into_body(), usize::MAX)
        .await?
        .to_vec())
}

#[tokio::test]
async fn a_reader_gets_the_bytes_and_nobody_else_learns_of_them() -> TestResult {
    let Some((upstream, f)) = remote().await? else {
        return Ok(());
    };
    let kb = f.kb("Files").await?;
    f.share(kb, &f.member, "view").await?;
    let open_doc = id(&uploaded(&f, kb, "Report.PDF", &[]).await?)?;
    let hidden_doc = id(&uploaded(&f, kb, "pay.pdf", &[f.owner.principal()]).await?)?;

    upstream.calls()?;
    for (who, doc, remote) in [
        (&f.owner, open_doc, "rkb_doc_1"),
        (&f.member, open_doc, "rkb_doc_1"),
        (&f.owner, hidden_doc, "rkb_doc_2"),
    ] {
        let res = open(&f, who, &file(kb, doc)).await?;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(header_of(&res, "content-type"), "application/pdf");
        assert!(header_of(&res, "content-disposition").starts_with("inline; filename="));
        assert_eq!(header_of(&res, "content-length"), PDF.len().to_string());
        assert_eq!(header_of(&res, "x-content-type-options"), "nosniff");
        assert_eq!(header_of(&res, "cache-control"), "private, no-store");
        let policy = header_of(&res, "content-security-policy");
        assert_eq!(policy, "default-src 'none'; sandbox");
        assert_eq!(bytes(res).await?, PDF);
        let asked = format!("GET /v1/documents/{remote}/raw");
        assert_eq!(upstream.calls()?, [asked]);
        let principals = upstream.shared.lock().map_err(|_| "poisoned")?;
        assert_eq!(principals.principals, who.principal());
    }

    let missing = file(kb, Uuid::now_v7());
    f.hidden(
        &f.member,
        Method::GET,
        &file(kb, hidden_doc),
        &missing,
        None,
    )
    .await?;
    f.unshare(kb, &f.member).await?;
    f.hidden(&f.member, Method::GET, &file(kb, open_doc), &missing, None)
        .await?;
    let Some((_, other)) = remote().await? else {
        return Ok(());
    };
    other
        .hidden(
            &other.owner,
            Method::GET,
            &file(kb, open_doc),
            &missing,
            None,
        )
        .await?;
    // Nobody who may not read was asked about.
    assert_eq!(upstream.calls()?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn what_a_browser_could_run_is_a_download_under_its_exact_name() -> TestResult {
    let Some((_upstream, f)) = remote().await? else {
        return Ok(());
    };
    let kb = f.kb("Files").await?;
    for (name, content_type, disposition) in [
        (
            "page.html",
            "application/octet-stream",
            "attachment; filename=\"page.html\"; filename*=UTF-8''page.html",
        ),
        (
            "logo.svg",
            "application/octet-stream",
            "attachment; filename=\"logo.svg\"; filename*=UTF-8''logo.svg",
        ),
        (
            "x\"; filename=\"y\r\nSet-Cookie: a=b.pdf",
            "application/pdf",
            "inline; filename=\"x_; filename=_ySet-Cookie: a=b.pdf\"; \
             filename*=UTF-8''x%22%3B%20filename%3D%22ySet-Cookie%3A%20a%3Db.pdf",
        ),
        (
            "報告 é.png",
            "image/png",
            "inline; filename=\"__ _.png\"; filename*=UTF-8''%E5%A0%B1%E5%91%8A%20%C3%A9.png",
        ),
    ] {
        let doc = id(&uploaded(&f, kb, name, &[]).await?)?;
        let res = open(&f, &f.owner, &file(kb, doc)).await?;
        assert_eq!(res.status(), StatusCode::OK, "{name}");
        assert_eq!(header_of(&res, "content-type"), content_type, "{name}");
        assert_eq!(header_of(&res, "content-disposition"), disposition);
        assert!(!res.headers().contains_key("set-cookie"), "{name}");
        assert_eq!(bytes(res).await?, PDF);
    }
    Ok(())
}

#[tokio::test]
async fn a_text_kept_here_has_no_file() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let kb = f.kb("Local").await?;
    let doc = id(&f.doc(kb, "Note", "Only text.", &[]).await?)?;
    // It is there and readable; only the file is not.
    f.get(&f.owner, &format!("/v1/kb/{kb}/documents/{doc}/content"))
        .await?;
    f.hidden(
        &f.owner,
        Method::GET,
        &file(kb, doc),
        &file(kb, Uuid::now_v7()),
        None,
    )
    .await
}

#[tokio::test]
async fn a_replacement_that_is_not_ready_is_not_the_file() -> TestResult {
    let Some((upstream, f)) = remote().await? else {
        return Ok(());
    };
    let kb = f.kb("Files").await?;
    let doc = id(&f.doc(kb, "Plan", "Text.", &[]).await?)?;
    // The service cannot run its job again, so the text is sent as a second copy.
    upstream.set(|state| {
        state.fail = vec![("POST /v1/jobs/rkb_job_1/retry".to_owned(), 409)];
        state
            .jobs
            .insert("rkb_job_2".to_owned(), ("running".to_owned(), None));
    })?;
    let again = format!("/v1/kb/{kb}/documents/{doc}/reindex");
    f.ok(&f.owner, Method::POST, &again, None).await?;
    assert!(upstream.calls()?.contains(&"POST /v1/documents".to_owned()));
    let res = open(&f, &f.owner, &file(kb, doc)).await?;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(upstream.calls()?, ["GET /v1/documents/rkb_doc_1/raw"]);
    Ok(())
}

#[tokio::test]
async fn an_answer_that_is_not_the_file_is_an_error() -> TestResult {
    let Some((upstream, f)) = remote().await? else {
        return Ok(());
    };
    let kb = f.kb("Files").await?;
    let doc = id(&uploaded(&f, kb, "a.pdf", &[]).await?)?;
    let path = file(kb, doc);

    let refused: [(RawAnswer, u16); 7] = [
        (|| StatusCode::UNAUTHORIZED.into_response(), 502),
        (|| StatusCode::FORBIDDEN.into_response(), 502),
        (|| StatusCode::NOT_FOUND.into_response(), 404),
        (|| StatusCode::INTERNAL_SERVER_ERROR.into_response(), 502),
        (|| (StatusCode::PARTIAL_CONTENT, PDF).into_response(), 502),
        (
            || (StatusCode::FOUND, [("location", "/x")]).into_response(),
            502,
        ),
        // Announced as larger than anything that can be uploaded.
        (|| vec![b'x'; 16 * MIB + 1].into_response(), 502),
    ];
    for (number, (raw, expected)) in refused.into_iter().enumerate() {
        upstream.set(|state| state.raw = Some(raw))?;
        let res = open(&f, &f.owner, &path).await?;
        assert_eq!(res.status().as_u16(), expected, "{number}");
        let code = if expected == 404 {
            "not_found"
        } else {
            "upstream_failed"
        };
        let error: Value = body_json(res).await?;
        assert_eq!(text_at(&error, "/error/code")?, code, "{number}");
    }

    // Over the wire, where a reader has only the end of the answer to go by. The broken ones send
    // enough that their start is on its way before they break.
    let origin = serve(f.app.clone()).await?;
    let client = reqwest::Client::builder().no_proxy().build()?;
    let download = async || -> TestResult<Result<usize, reqwest::Error>> {
        let res = client
            .get(format!("{origin}{path}"))
            .bearer_auth(&f.owner.token)
            .send()
            .await?;
        assert_eq!(res.status().as_u16(), 200);
        Ok(res.bytes().await.map(|bytes| bytes.len()))
    };
    let answers: [(RawAnswer, Option<usize>); 4] = [
        (|| chunked(16, MIB, false), Some(16 * MIB)),
        (|| chunked(17, MIB, false), None),
        (|| chunked(2, MIB, true), None),
        (
            || {
                let mut res = chunked(2, MIB, true);
                res.headers_mut()
                    .insert(header::CONTENT_LENGTH, header::HeaderValue::from(3 * MIB));
                res
            },
            None,
        ),
    ];
    for (number, (raw, expected)) in answers.into_iter().enumerate() {
        upstream.set(|state| state.raw = Some(raw))?;
        assert_eq!(download().await?.ok(), expected, "{number}");
    }
    Ok(())
}
