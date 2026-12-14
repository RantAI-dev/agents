//! The file a document was made from, streamed from the service that holds it.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use agents_kernel::{ApiError, ErrorCode};
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, Uri, header};
use axum::response::Response;
use futures_core::Stream;
use tokio::time::{Sleep, sleep, timeout};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::kb_remote::{MAX_KB_RAW_FILE_BYTES, kb_upstream_error, load_doc_for_read};
use super::mcp_oauth::url_encode;
use super::not_found;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::authenticate;
use crate::routes_workspace::common::ApiResult;

/// No larger file can be uploaded here, so a longer answer is not a file of ours.
const MAX_FILE_BYTES: usize = MAX_KB_RAW_FILE_BYTES;
/// How long the service may be silent, before its answer and in the middle of it.
const SILENCE: Duration = Duration::from_secs(30);
const MAX_NAME_CHARS: usize = 255;

fn upstream_failed() -> ApiError {
    ApiError::new(ErrorCode::UpstreamFailed)
}

/// The type to show a file as, by the name it was uploaded under. Only what a browser displays
/// without running anything; all else, HTML and SVG above all, is a download of plain bytes.
fn shown_type(filename: &str) -> Option<&'static str> {
    let (_, extension) = filename.trim().rsplit_once('.')?;
    match extension.to_ascii_lowercase().as_str() {
        "pdf" => Some("application/pdf"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// RFC 6266: the exact name in `filename*`, and one in plain ASCII for clients that do not know it.
fn disposition(kind: &str, filename: &str) -> String {
    let name: String = filename
        .trim()
        .chars()
        .filter(|letter| !letter.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    let name = if name.is_empty() { "document" } else { &name };
    let plain: String = name
        .chars()
        .map(|letter| match letter {
            '"' | '\\' | '/' | '%' => '_',
            ' '..='~' => letter,
            _ => '_',
        })
        .collect();
    format!(
        "{kind}; filename=\"{plain}\"; filename*=UTF-8''{}",
        url_encode(name)
    )
}

type Chunks = Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>;

/// The body of the service's answer. One that breaks, falls silent or grows too long ends in an
/// error, which breaks our own answer too: the reader must not take a part for the file.
struct FileBody {
    chunks: Chunks,
    room: usize,
    silence: Duration,
    /// Runs only while we wait for the service, not while the reader is slow.
    waiting: Option<Pin<Box<Sleep>>>,
}

impl FileBody {
    fn new(chunks: Chunks, room: usize, silence: Duration) -> Self {
        Self {
            chunks,
            room,
            silence,
            waiting: None,
        }
    }
}

fn broken(reason: &'static str) -> Poll<Option<io::Result<Bytes>>> {
    tracing::warn!(reason, "a file of rantai-kb was not sent to its end");
    Poll::Ready(Some(Err(io::Error::other(reason))))
}

impl Stream for FileBody {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.chunks.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                self.waiting = None;
                match self.room.checked_sub(chunk.len()) {
                    Some(room) => {
                        self.room = room;
                        Poll::Ready(Some(Ok(chunk)))
                    }
                    None => broken("too_long"),
                }
            }
            Poll::Ready(Some(Err(_))) => broken("connection_lost"),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => {
                let silence = self.silence;
                let waiting = self.waiting.get_or_insert_with(|| Box::pin(sleep(silence)));
                match waiting.as_mut().poll(cx) {
                    Poll::Ready(()) => broken("silent"),
                    Poll::Pending => Poll::Pending,
                }
            }
        }
    }
}

#[utoipa::path(
    get, path = "/v1/kb/{id}/documents/{docId}/file", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("docId" = Uuid, Path)),
    responses(
        (status = 200, description = "The original file. PDF, PNG, JPEG, GIF and WebP have their own \
            type and are `inline`; everything else is an `application/octet-stream` attachment."),
        (status = 404, description = "No such document, or one of which only the text is kept"),
        (status = 502), (status = 503)
    )
)]
async fn get_document_file(
    State(state): State<AppState>,
    Path((id, doc_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let doc = load_doc_for_read(&state, &principal, id, doc_id).await?;
        let remote_id = doc.external_doc_id.as_deref().ok_or_else(not_found)?;
        let service = state
            .rantai_kb
            .as_ref()
            .ok_or_else(|| ApiError::new(ErrorCode::Unavailable))?;
        let answer = timeout(
            SILENCE,
            service.get_document_raw(remote_id, &doc.principals),
        )
        .await
        .map_err(|_| upstream_failed())?
        .map_err(kb_upstream_error)?;
        let length = answer.content_length();
        if length.is_some_and(|length| usize::try_from(length).map_or(true, |l| l > MAX_FILE_BYTES))
        {
            tracing::warn!("rantai-kb announced a file that is larger than any upload");
            return Err(upstream_failed());
        }

        let chunks = Box::pin(answer.bytes_stream());
        let body = FileBody::new(chunks, MAX_FILE_BYTES, SILENCE);
        let mut response = Response::new(Body::from_stream(body));
        let headers = response.headers_mut();
        let (kind, content_type) = match shown_type(&doc.filename) {
            Some(shown) => ("inline", shown),
            None => ("attachment", "application/octet-stream"),
        };
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        if let Some(length) = length {
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        }
        let disposition = HeaderValue::from_str(&disposition(kind, &doc.filename))
            .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
        headers.insert(header::CONTENT_DISPOSITION, disposition);
        for (name, value) in [
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            // A copy in the browser would outlive the reader's access to the document.
            (header::CACHE_CONTROL, "private, no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox",
            ),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        Ok(response)
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(get_document_file))
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;

    use super::*;

    #[test]
    fn a_name_cannot_leave_its_header() {
        for (name, expected) in [
            (
                "a b.pdf",
                r#"inline; filename="a b.pdf"; filename*=UTF-8''a%20b.pdf"#,
            ),
            (
                "a\"; x=\"\r\nSet-Cookie: b\\.pdf",
                "inline; filename=\"a_; x=_Set-Cookie: b_.pdf\"; \
                 filename*=UTF-8''a%22%3B%20x%3D%22Set-Cookie%3A%20b%5C.pdf",
            ),
            (
                "Résumé 報告.pdf",
                "inline; filename=\"R_sum_ __.pdf\"; \
                 filename*=UTF-8''R%C3%A9sum%C3%A9%20%E5%A0%B1%E5%91%8A.pdf",
            ),
            (
                "\n",
                "inline; filename=\"document\"; filename*=UTF-8''document",
            ),
        ] {
            let made = disposition("inline", name);
            assert_eq!(made, expected);
            assert!(HeaderValue::from_str(&made).is_ok(), "{made}");
        }
    }

    #[test]
    fn only_listed_types_are_shown() {
        for name in ["a.PDF", "a.b.png", "a.jpg", "a.jpeg", "a.gif", "a.webp "] {
            assert!(shown_type(name).is_some(), "{name}");
        }
        for name in [
            "a.html",
            "a.svg",
            "a.xml",
            "a.pdf.html",
            "pdf",
            "",
            "a.",
            "a.txt",
        ] {
            assert_eq!(shown_type(name), None, "{name}");
        }
    }

    /// Never says anything.
    struct Silent;

    impl Stream for Silent {
        type Item = Result<Bytes, reqwest::Error>;

        fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Pending
        }
    }

    #[tokio::test]
    async fn a_service_that_falls_silent_is_an_error() {
        let mut body = FileBody::new(Box::pin(Silent), 10, Duration::from_millis(10));
        let next = poll_fn(|cx| Pin::new(&mut body).poll_next(cx));
        let next = timeout(Duration::from_secs(10), next).await;
        assert!(matches!(next, Ok(Some(Err(_)))), "{next:?}");
    }
}
