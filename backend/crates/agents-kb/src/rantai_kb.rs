//! `KnowledgePort` delegating heavy document RAG to the external `rantai-kb` service.
//!
//! Authorization is enforced by the port itself: [`KnowledgePort::search_authorized`] intersects
//! the caller's requested knowledge bases with the IDs the caller is actually granted *before*
//! any HTTP request leaves the process. An empty intersection returns `Ok(Vec::new())` without
//! contacting `rantai-kb` at all (zero-trust contract).

use std::future::Future;

use agents_egress::{EgressError, EgressPolicy};
use agents_kernel::TenantId;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use utoipa::ToSchema;
use uuid::Uuid;

/// A tenant-scoped knowledge search request forwarded to `rantai-kb`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeSearchRequest {
    pub tenant_id: TenantId,
    pub knowledge_base_ids: Vec<Uuid>,
    pub query: String,
    pub top_k: u32,
    pub filters: Option<serde_json::Value>,
}

/// One citation returned by `rantai-kb`; unknown upstream fields are ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CitationHit {
    pub document_id: Uuid,
    pub chunk_id: Uuid,
    pub title: String,
    pub page_number: Option<u32>,
    pub snippet: String,
    pub score: f32,
}

/// Failures are intentionally opaque: internal causes are logged, never leaked to callers.
#[derive(Debug, Error)]
pub enum KnowledgeError {
    #[error("invalid rantai-kb endpoint")]
    InvalidEndpoint,
    #[error("rantai-kb endpoint rejected by egress policy")]
    Egress(#[from] EgressError),
    #[error("rantai-kb search request failed")]
    Transport,
    #[error("rantai-kb search returned an error status")]
    Upstream,
    #[error("rantai-kb did not accept the request")]
    Rejected,
    /// A `401` or `403`. It is about our API key: what a person may not read is a `404`.
    #[error("rantai-kb refused our API key")]
    Forbidden,
    /// A `409` to an upload: the service compares files and has this one already.
    #[error("rantai-kb refused a file it already holds")]
    Duplicate,
    #[error("rantai-kb resource not found")]
    NotFound,
    #[error("rantai-kb search response could not be decoded")]
    Decode,
}

impl KnowledgeError {
    /// The error for a response whose status is not a success.
    pub(crate) fn from_status(status: u16) -> Self {
        match status {
            401 | 403 => Self::Forbidden,
            404 => Self::NotFound,
            408 | 429 | 500..=599 => Self::Upstream,
            _ => Self::Rejected,
        }
    }

    /// Whether the service could not be reached or could not answer right now.
    ///
    /// Only then may the text stored on our side stand in for its answer. Every other failure is an
    /// answer, and showing our copy after a refusal would go around it.
    #[must_use]
    pub fn is_unavailable(&self) -> bool {
        matches!(self, Self::Transport | Self::Upstream)
    }

    /// A fixed name to store or log. It never holds anything the service said.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidEndpoint => "invalid_endpoint",
            Self::Egress(_) => "egress_refused",
            Self::Transport => "unreachable",
            Self::Upstream => "upstream_failed",
            Self::Rejected => "rejected",
            Self::Forbidden => "forbidden",
            Self::Duplicate => "duplicate",
            Self::NotFound => "not_found",
            Self::Decode => "undecodable",
        }
    }
}

/// Wire contract of `rantai-kb`'s search endpoint: a conventional list envelope.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchResponse {
    data: Vec<CitationHit>,
}

/// Trim a request down to the knowledge bases the caller is authorized to read.
///
/// Returns `None` when nothing remains, which is the signal to skip the upstream call entirely.
#[must_use]
pub fn restrict_to_authorized_kbs(
    mut req: KnowledgeSearchRequest,
    authorized_kb_ids: &[Uuid],
) -> Option<KnowledgeSearchRequest> {
    req.knowledge_base_ids
        .retain(|id| authorized_kb_ids.contains(id));
    (!req.knowledge_base_ids.is_empty()).then_some(req)
}

/// Async port consumed by `agents-runtime`; implementors only need an unchecked upstream call.
///
/// The `search_authorized` default method is the only boundary-facing entry point: it applies
/// the authorization intersection and cannot be reached without it.
pub trait KnowledgePort: Send + Sync {
    fn backend_name(&self, tenant_id: TenantId) -> &'static str;

    /// Raw upstream call. Use [`Self::search_authorized`] at every caller boundary.
    fn search_unchecked(
        &self,
        req: KnowledgeSearchRequest,
    ) -> impl Future<Output = Result<Vec<CitationHit>, KnowledgeError>> + Send;

    /// Drops unauthorized KB IDs and returns no hits (with no upstream call) if none remain.
    fn search_authorized(
        &self,
        req: KnowledgeSearchRequest,
        authorized_kb_ids: &[Uuid],
    ) -> impl Future<Output = Result<Vec<CitationHit>, KnowledgeError>> + Send {
        async move {
            let Some(req) = restrict_to_authorized_kbs(req, authorized_kb_ids) else {
                return Ok(Vec::new());
            };
            self.search_unchecked(req).await
        }
    }
}

/// Production adapter: DNS-pinned, SSRF-checked HTTP client for `rantai-kb`.
#[derive(Debug, Clone)]
pub struct RantaiKbClient {
    http: reqwest::Client,
    url: reqwest::Url,
}

impl RantaiKbClient {
    /// Resolves the endpoint and pins its socket addresses through `agents-egress`.
    ///
    /// # Errors
    /// Returns [`KnowledgeError::Egress`] if the URL is malformed or resolves to a private,
    /// loopback, link-local, metadata, or otherwise non-public address.
    pub async fn new(
        endpoint: impl AsRef<str>,
        policy: EgressPolicy,
    ) -> Result<Self, KnowledgeError> {
        let (http, url) = agents_egress::build_pinned_client(endpoint.as_ref(), &policy).await?;
        Ok(Self { http, url })
    }

    /// Test-only constructor for an in-process stub bound to `127.0.0.1`.
    ///
    /// It deliberately skips DNS pinning: never use it in a production composition root.
    ///
    /// # Errors
    /// Returns [`KnowledgeError::InvalidEndpoint`] if `endpoint` is not a valid URL.
    pub fn allow_loopback_for_tests(endpoint: impl AsRef<str>) -> Result<Self, KnowledgeError> {
        let url =
            reqwest::Url::parse(endpoint.as_ref()).map_err(|_| KnowledgeError::InvalidEndpoint)?;
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .build()
            .map_err(|err| {
                tracing::warn!(msg = "rantai_kb_test_client_build_failed", error = %err);
                KnowledgeError::Transport
            })?;
        Ok(Self { http, url })
    }
}

impl KnowledgePort for RantaiKbClient {
    fn backend_name(&self, _tenant_id: TenantId) -> &'static str {
        "rantai-kb"
    }

    async fn search_unchecked(
        &self,
        req: KnowledgeSearchRequest,
    ) -> Result<Vec<CitationHit>, KnowledgeError> {
        let tenant_header = req.tenant_id.to_string();
        let response = self
            .http
            .post(self.url.clone())
            .header("X-Tenant-Id", tenant_header)
            .json(&req)
            .send()
            .await
            .map_err(|err| {
                tracing::warn!(msg = "rantai_kb_transport_failed", error = %err);
                KnowledgeError::Transport
            })?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            tracing::warn!(msg = "rantai_kb_upstream_failed", status = %response.status());
            return Err(KnowledgeError::from_status(status));
        }
        let payload: SearchResponse = response.json().await.map_err(|err| {
            tracing::warn!(msg = "rantai_kb_decode_failed", error = %err);
            KnowledgeError::Decode
        })?;
        Ok(payload.data)
    }
}

/// In-process adapter for local development and port-level tests; no network I/O.
#[derive(Debug, Clone, Default)]
pub struct InMemoryKnowledgeStub {
    hits: Vec<CitationHit>,
}

impl InMemoryKnowledgeStub {
    #[must_use]
    pub fn new(hits: Vec<CitationHit>) -> Self {
        Self { hits }
    }
}

impl KnowledgePort for InMemoryKnowledgeStub {
    fn backend_name(&self, _tenant_id: TenantId) -> &'static str {
        "in-memory"
    }

    async fn search_unchecked(
        &self,
        req: KnowledgeSearchRequest,
    ) -> Result<Vec<CitationHit>, KnowledgeError> {
        let limit = usize::try_from(req.top_k).unwrap_or(usize::MAX);
        Ok(self.hits.iter().take(limit).cloned().collect())
    }
}
