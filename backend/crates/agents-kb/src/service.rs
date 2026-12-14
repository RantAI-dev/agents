//! Full `rantai-kb` v1.0.2 HTTP client with Bearer auth, server-side `X-KB-Principals` ACL
//! enforcement, pure-Rust multipart upload (55 formats), progressive outline/content reading,
//! typed table queries, and operator-pinned egress transport.

use std::time::Duration;

use agents_egress::{EgressPolicy, build_pinned_client};
use reqwest::StatusCode;
use reqwest::header::{
    AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, TRANSFER_ENCODING,
};
use reqwest::redirect::Policy;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tracing::{error, warn};
use uuid::Uuid;

use crate::page_numbers;
use crate::rantai_kb::KnowledgeError;
use crate::types::{
    ContentSelector, KbConfigProblem, KeyCheck, RemoteContentResponse, RemoteFormatsResponse,
    RemoteHealthResponse, RemoteIngestResponse, RemoteJobView, RemoteKbView, RemoteSearchRequest,
    RemoteSearchResponse, RemoteStructureResponse, RemoteTableDto, RemoteTableQueryResult,
    RemoteUploadOptions,
};

const PRINCIPALS_HEADER: HeaderName = HeaderName::from_static("x-kb-principals");
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);
/// For a whole file, which goes no faster than the person who downloads it.
const RAW_TIMEOUT: Duration = Duration::from_secs(600);
/// Somebody waits for the answer, and there is another one a minute later.
const KEY_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
/// Nobody. It only makes the service look at whether our key may name principals at all.
const KEY_CHECK_PRINCIPAL: &str = "user:00000000-0000-0000-0000-000000000000";

/// What the API key needs: reading, uploading, and saying for whom it reads.
pub const KEY_SCOPES: &str = "kb:read,kb:write,kb:assert-principals";

/// The error for a response that is not a success, logged without its body: that can repeat a file
/// name or the text of a document.
fn failure(status: StatusCode) -> KnowledgeError {
    let failure = KnowledgeError::from_status(status.as_u16());
    if matches!(failure, KnowledgeError::Forbidden) {
        error!(
            status = status.as_u16(),
            needed_scopes = KEY_SCOPES,
            "rantai-kb refused RANTAI_KB_API_KEY; it needs a valid key with every needed scope"
        );
    } else {
        warn!(status = status.as_u16(), "rantai-kb upstream error");
    }
    failure
}

/// Authenticated `rantai-kb` v1.0.2 REST client bound to one operator-configured service origin.
#[derive(Debug, Clone)]
pub struct RantaiKbService {
    origin: String,
    api_key: String,
    http: reqwest::Client,
}

impl RantaiKbService {
    /// The service `RANTAI_KB_URL` and `RANTAI_KB_API_KEY` name, or `None` when one of them is
    /// missing. `RANTAI_KB_ALLOW_PRIVATE=true` accepts a private or loopback address.
    ///
    /// The API server and the worker both read their configuration here, so they cannot disagree.
    ///
    /// # Errors
    /// Returns [`KnowledgeError`] when the address is malformed, refused or does not resolve.
    pub async fn from_env() -> Result<Option<Self>, KnowledgeError> {
        let set = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let (Some(url), Some(api_key)) = (set("RANTAI_KB_URL"), set("RANTAI_KB_API_KEY")) else {
            return Ok(None);
        };
        let allow_private = set("RANTAI_KB_ALLOW_PRIVATE")
            .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");
        if allow_private {
            Self::with_pinned_origin(&url, api_key).map(Some)
        } else {
            Self::new(&url, api_key, EgressPolicy::default())
                .await
                .map(Some)
        }
    }

    /// Connects to a public `rantai-kb` origin through `agents-egress` DNS pinning.
    pub async fn new(
        origin: impl AsRef<str>,
        api_key: impl Into<String>,
        policy: EgressPolicy,
    ) -> Result<Self, KnowledgeError> {
        let trimmed = origin.as_ref().trim().trim_end_matches('/').to_owned();
        let (http, _) = build_pinned_client(&trimmed, &policy).await?;
        Ok(Self {
            origin: trimmed,
            api_key: api_key.into(),
            http,
        })
    }

    /// Connects to an operator-pinned private/Tailscale/loopback `rantai-kb` origin (e.g.
    /// `http://100.109.77.16:18300` or `http://127.0.0.1:PORT`) with `no_proxy()` and
    /// `Policy::none()` redirects enforced.
    pub fn with_pinned_origin(
        origin: impl AsRef<str>,
        api_key: impl Into<String>,
    ) -> Result<Self, KnowledgeError> {
        let trimmed = origin.as_ref().trim().trim_end_matches('/').to_owned();
        let parsed = reqwest::Url::parse(&trimmed).map_err(|_| KnowledgeError::InvalidEndpoint)?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err(KnowledgeError::InvalidEndpoint);
        }
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|_| KnowledgeError::Transport)?;
        Ok(Self {
            origin: trimmed,
            api_key: api_key.into(),
            http,
        })
    }

    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin)
    }

    fn auth_headers(&self, principals: &[String]) -> Result<HeaderMap, KnowledgeError> {
        let mut map = HeaderMap::new();
        let bearer = format!("Bearer {}", self.api_key);
        let auth_val =
            HeaderValue::from_str(&bearer).map_err(|_| KnowledgeError::InvalidEndpoint)?;
        map.insert(AUTHORIZATION, auth_val);
        if !principals.is_empty() {
            let joined = principals.join(",");
            if let Ok(val) = HeaderValue::from_str(&joined) {
                map.insert(PRINCIPALS_HEADER, val);
            }
        }
        Ok(map)
    }

    async fn decode_json<T: DeserializeOwned>(
        &self,
        res: reqwest::Response,
    ) -> Result<T, KnowledgeError> {
        let status = res.status();
        if !status.is_success() {
            return Err(failure(status));
        }
        res.json::<T>().await.map_err(|err| {
            // The connection can also break or time out while the body is read.
            if err.is_timeout() || err.is_body() {
                return KnowledgeError::Transport;
            }
            warn!(error = %err, "rantai-kb decode failed");
            KnowledgeError::Decode
        })
    }

    pub async fn health(&self) -> Result<RemoteHealthResponse, KnowledgeError> {
        let res = self
            .http
            .get(self.url("/v1/health"))
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        self.decode_json(res).await
    }

    pub async fn formats(&self) -> Result<RemoteFormatsResponse, KnowledgeError> {
        let res = self
            .http
            .get(self.url("/v1/formats"))
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        self.decode_json(res).await
    }

    pub async fn create_kb(
        &self,
        name: &str,
        description: &str,
    ) -> Result<RemoteKbView, KnowledgeError> {
        let res = self
            .http
            .post(self.url("/v1/knowledge-bases"))
            .headers(self.auth_headers(&[])?)
            .json(&json!({ "name": name, "description": description }))
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        let val: Value = self.decode_json(res).await?;
        let inner = val.get("knowledgeBase").cloned().unwrap_or(val);
        serde_json::from_value(inner).map_err(|err| {
            warn!(error = %err, "rantai-kb create_kb decode failed");
            KnowledgeError::Decode
        })
    }

    pub async fn delete_kb(&self, remote_kb_id: &str) -> Result<(), KnowledgeError> {
        let res = self
            .http
            .delete(self.url(&format!("/v1/knowledge-bases/{}", encode_seg(remote_kb_id))))
            .headers(self.auth_headers(&[])?)
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        if res.status().is_success() || res.status().as_u16() == 404 {
            Ok(())
        } else {
            Err(failure(res.status()))
        }
    }

    /// Uploads a binary or text file (55 supported formats) to `POST /v1/documents` via
    /// pure-Rust `multipart/form-data` encoding.
    pub async fn upload_document(
        &self,
        opts: &RemoteUploadOptions<'_>,
    ) -> Result<RemoteIngestResponse, KnowledgeError> {
        let boundary = format!("----RantaiKb{}", Uuid::now_v7().simple());
        let body = build_multipart(&boundary, opts);
        let mut headers = self.auth_headers(&[])?;
        let ct = HeaderValue::from_str(&format!("multipart/form-data; boundary={boundary}"))
            .map_err(|_| KnowledgeError::Transport)?;
        headers.insert(CONTENT_TYPE, ct);
        let res = self
            .http
            .post(self.url("/v1/documents"))
            .timeout(UPLOAD_TIMEOUT)
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        if res.status() == StatusCode::CONFLICT {
            error!(
                "rantai-kb refused a file it already holds; it must run with KB_UPLOAD_DEDUPE=off, \
                 because duplicates are checked here, where access to them is known"
            );
            return Err(KnowledgeError::Duplicate);
        }
        self.decode_json(res).await
    }

    pub async fn get_job(&self, job_id: &str) -> Result<RemoteJobView, KnowledgeError> {
        let res = self
            .http
            .get(self.url(&format!("/v1/jobs/{}", encode_seg(job_id))))
            .headers(self.auth_headers(&[])?)
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        self.decode_json(res).await
    }

    pub async fn retry_job(&self, job_id: &str) -> Result<String, KnowledgeError> {
        let res = self
            .http
            .post(self.url(&format!("/v1/jobs/{}/retry", encode_seg(job_id))))
            .headers(self.auth_headers(&[])?)
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        let val: Value = self.decode_json(res).await?;
        val.get("jobId")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .ok_or(KnowledgeError::Decode)
    }

    pub async fn delete_document(&self, remote_doc_id: &str) -> Result<(), KnowledgeError> {
        let res = self
            .http
            .delete(self.url(&format!("/v1/documents/{}", encode_seg(remote_doc_id))))
            .headers(self.auth_headers(&[])?)
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        if res.status().is_success() || res.status().as_u16() == 404 {
            Ok(())
        } else {
            Err(failure(res.status()))
        }
    }

    pub async fn search(
        &self,
        req: &RemoteSearchRequest,
        principals: &[String],
    ) -> Result<RemoteSearchResponse, KnowledgeError> {
        let res = self
            .http
            .post(self.url("/v1/search"))
            .headers(self.auth_headers(principals)?)
            .json(&page_numbers::search_to_service(req))
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        Ok(page_numbers::search(self.decode_json(res).await?))
    }

    pub async fn list_documents(
        &self,
        remote_kb_ids: &[String],
        principals: &[String],
        limit: u32,
    ) -> Result<Value, KnowledgeError> {
        let mut req = self
            .http
            .get(self.url("/v1/documents"))
            .headers(self.auth_headers(principals)?)
            .query(&[("limit", limit.clamp(1, 100).to_string())]);
        if !remote_kb_ids.is_empty() {
            req = req.query(&[("knowledgeBaseIds", remote_kb_ids.join(","))]);
        }
        let res = req.send().await.map_err(|_| KnowledgeError::Transport)?;
        self.decode_json(res).await
    }

    /// Asks whether the service takes our key and lets it name the people it reads for. Without that
    /// scope uploads work while nothing can be found or read.
    pub async fn check_key(&self) -> KeyCheck {
        let Ok(headers) = self.auth_headers(&[KEY_CHECK_PRINCIPAL.to_owned()]) else {
            return KeyCheck::Refused(KbConfigProblem::KeyRejected);
        };
        let answer = self
            .http
            .get(self.url("/v1/documents"))
            .timeout(KEY_CHECK_TIMEOUT)
            .headers(headers)
            .query(&[("limit", "1")])
            .send()
            .await;
        match answer.map(|res| res.status()) {
            Ok(StatusCode::UNAUTHORIZED) => KeyCheck::Refused(KbConfigProblem::KeyRejected),
            Ok(StatusCode::FORBIDDEN) => KeyCheck::Refused(KbConfigProblem::KeyScopeMissing),
            Ok(status) if status.is_success() => KeyCheck::Accepted,
            _ => KeyCheck::Unknown,
        }
    }

    /// The file a document was made from, as an answer whose body is still to be read. Its end can be
    /// told from a broken connection.
    pub async fn get_document_raw(
        &self,
        remote_doc_id: &str,
        principals: &[String],
    ) -> Result<reqwest::Response, KnowledgeError> {
        let res = self
            .http
            .get(self.url(&format!("/v1/documents/{}/raw", encode_seg(remote_doc_id))))
            .timeout(RAW_TIMEOUT)
            .headers(self.auth_headers(principals)?)
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        // Any other success, such as a part of the file, is not the file.
        if res.status() != StatusCode::OK {
            return Err(failure(res.status()));
        }
        // Without either header the body ends when the connection does, for whatever reason.
        if res.content_length().is_none() && !res.headers().contains_key(TRANSFER_ENCODING) {
            warn!("rantai-kb sent a file without its length");
            return Err(KnowledgeError::Decode);
        }
        Ok(res)
    }

    pub async fn get_document_structure(
        &self,
        remote_doc_id: &str,
        principals: &[String],
    ) -> Result<RemoteStructureResponse, KnowledgeError> {
        let res = self
            .http
            .get(self.url(&format!(
                "/v1/documents/{}/structure",
                encode_seg(remote_doc_id)
            )))
            .headers(self.auth_headers(principals)?)
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        Ok(page_numbers::structure(self.decode_json(res).await?))
    }

    pub async fn get_document_content(
        &self,
        remote_doc_id: &str,
        selector: &ContentSelector,
        max_chars: Option<u32>,
        principals: &[String],
    ) -> Result<RemoteContentResponse, KnowledgeError> {
        let mut params: Vec<(&str, String)> = Vec::new();
        match selector {
            ContentSelector::Whole => {}
            ContentSelector::Section(sec) => params.push(("section", sec.clone())),
            ContentSelector::PageRange { start, end } => {
                params.push(("pageStart", page_numbers::to_service(*start).to_string()));
                params.push(("pageEnd", page_numbers::to_service(*end).to_string()));
            }
            ContentSelector::ChunkRange { start, end } => {
                params.push(("chunkStart", start.to_string()));
                params.push(("chunkEnd", end.to_string()));
            }
            ContentSelector::Cursor(cursor) => params.push(("cursor", cursor.clone())),
        }
        if let Some(mc) = max_chars {
            params.push(("maxChars", mc.clamp(500, 50_000).to_string()));
        }
        let res = self
            .http
            .get(self.url(&format!(
                "/v1/documents/{}/content",
                encode_seg(remote_doc_id)
            )))
            .headers(self.auth_headers(principals)?)
            .query(&params)
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        Ok(page_numbers::content(self.decode_json(res).await?))
    }

    pub async fn get_document_intelligence(
        &self,
        remote_doc_id: &str,
        principals: &[String],
    ) -> Result<Value, KnowledgeError> {
        let res = self
            .http
            .get(self.url(&format!(
                "/v1/documents/{}/intelligence",
                encode_seg(remote_doc_id)
            )))
            .headers(self.auth_headers(principals)?)
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        self.decode_json(res).await
    }

    pub async fn list_tables(
        &self,
        remote_doc_id: Option<&str>,
        principals: &[String],
    ) -> Result<Vec<RemoteTableDto>, KnowledgeError> {
        let mut req = self
            .http
            .get(self.url("/v1/tables"))
            .headers(self.auth_headers(principals)?);
        if let Some(doc_id) = remote_doc_id {
            req = req.query(&[("documentId", doc_id)]);
        }
        let res = req.send().await.map_err(|_| KnowledgeError::Transport)?;
        let val: Value = self.decode_json(res).await?;
        let arr = val.get("tables").cloned().unwrap_or(val);
        serde_json::from_value(arr).map_err(|_| KnowledgeError::Decode)
    }

    pub async fn get_table(
        &self,
        table_id: &str,
        principals: &[String],
    ) -> Result<RemoteTableDto, KnowledgeError> {
        let res = self
            .http
            .get(self.url(&format!("/v1/tables/{}", encode_seg(table_id))))
            .headers(self.auth_headers(principals)?)
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        let val: Value = self.decode_json(res).await?;
        let inner = val.get("table").cloned().unwrap_or(val);
        serde_json::from_value(inner).map_err(|_| KnowledgeError::Decode)
    }

    pub async fn query_table(
        &self,
        table_id: &str,
        query: &Value,
        principals: &[String],
    ) -> Result<RemoteTableQueryResult, KnowledgeError> {
        let res = self
            .http
            .post(self.url(&format!("/v1/tables/{}/query", encode_seg(table_id))))
            .headers(self.auth_headers(principals)?)
            .json(query)
            .send()
            .await
            .map_err(|_| KnowledgeError::Transport)?;
        self.decode_json(res).await
    }
}

fn encode_seg(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(*byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn push_field(buf: &mut Vec<u8>, boundary: &str, name: &str, value: &str) {
    buf.extend_from_slice(b"--");
    buf.extend_from_slice(boundary.as_bytes());
    buf.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
    buf.extend_from_slice(name.as_bytes());
    buf.extend_from_slice(b"\"\r\n\r\n");
    buf.extend_from_slice(value.as_bytes());
    buf.extend_from_slice(b"\r\n");
}

fn build_multipart(boundary: &str, opts: &RemoteUploadOptions<'_>) -> Vec<u8> {
    let mut buf = Vec::with_capacity(opts.bytes.len().saturating_add(1024));
    if let Some(title) = opts.title.filter(|t| !t.trim().is_empty()) {
        push_field(&mut buf, boundary, "title", title.trim());
    }
    if !opts.knowledge_base_ids.is_empty() {
        let kbs =
            serde_json::to_string(opts.knowledge_base_ids).unwrap_or_else(|_| "[]".to_owned());
        push_field(&mut buf, boundary, "knowledgeBaseIds", &kbs);
    }
    if let Some(ext) = opts.external_ref.filter(|s| !s.trim().is_empty()) {
        push_field(&mut buf, boundary, "externalRef", ext.trim());
    }
    if let Some(dk) = opts.doc_key.filter(|s| !s.trim().is_empty()) {
        push_field(&mut buf, boundary, "docKey", dk.trim());
    }
    if let Some(ver) = opts.version.filter(|s| !s.trim().is_empty()) {
        push_field(&mut buf, boundary, "version", ver.trim());
    }
    if let Some(ef) = opts.effective_from.filter(|s| !s.trim().is_empty()) {
        push_field(&mut buf, boundary, "effectiveFrom", ef.trim());
    }
    if let Some(et) = opts.effective_to.filter(|s| !s.trim().is_empty()) {
        push_field(&mut buf, boundary, "effectiveTo", et.trim());
    }
    if !opts.acl_principals.is_empty() {
        let acls = serde_json::to_string(opts.acl_principals).unwrap_or_else(|_| "[]".to_owned());
        push_field(&mut buf, boundary, "aclPrincipals", &acls);
    }
    if let Some(tp) = opts.table_privacy.filter(|s| !s.trim().is_empty()) {
        push_field(&mut buf, boundary, "tablePrivacy", tp.trim());
    }

    let safe_name = opts.filename.replace(['"', '\r', '\n'], "_");
    buf.extend_from_slice(b"--");
    buf.extend_from_slice(boundary.as_bytes());
    buf.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"file\"; filename=\"");
    buf.extend_from_slice(safe_name.as_bytes());
    buf.extend_from_slice(b"\"\r\nContent-Type: application/octet-stream\r\n\r\n");
    buf.extend_from_slice(opts.bytes);
    buf.extend_from_slice(b"\r\n--");
    buf.extend_from_slice(boundary.as_bytes());
    buf.extend_from_slice(b"--\r\n");
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::KbScope;

    #[test]
    fn kb_scope_distinguishes_disjoint_empty_from_all_visible() {
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        assert_eq!(
            KbScope::narrow(&[a], Some(&[b]), true),
            KbScope::Only(vec![])
        );
        assert_eq!(
            KbScope::narrow(&[a], Some(&[a, b]), true),
            KbScope::Only(vec![a])
        );
        assert_eq!(KbScope::narrow(&[], None, true), KbScope::AllVisible);
        assert_eq!(KbScope::narrow(&[], None, false), KbScope::Disabled);
    }

    #[test]
    fn only_a_service_that_cannot_answer_is_unavailable() {
        for status in [408, 429, 500, 502, 503, 504] {
            assert!(
                KnowledgeError::from_status(status).is_unavailable(),
                "{status}"
            );
        }
        for status in [301, 400, 401, 403, 404, 409, 410, 422] {
            assert!(
                !KnowledgeError::from_status(status).is_unavailable(),
                "{status}"
            );
        }
        assert!(KnowledgeError::Transport.is_unavailable());
        assert!(!KnowledgeError::Decode.is_unavailable());
    }

    #[test]
    fn multipart_payload_encodes_fields_and_binary() {
        let kbs = vec!["kb-1".to_owned()];
        let opts = RemoteUploadOptions {
            filename: "report.pdf",
            bytes: b"%PDF-1.4",
            title: Some("Q4 Report"),
            knowledge_base_ids: &kbs,
            ..RemoteUploadOptions::default()
        };
        let body = build_multipart("TESTBOUND", &opts);
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"title\"\r\n\r\nQ4 Report"));
        assert!(text.contains("name=\"knowledgeBaseIds\"\r\n\r\n[\"kb-1\"]"));
        assert!(text.contains("filename=\"report.pdf\""));
        assert!(text.contains("%PDF-1.4"));
        assert!(text.ends_with("--TESTBOUND--\r\n"));
    }
}
