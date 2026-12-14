//! Typed wire DTOs matching `rantai-kb` v1.0.2 OpenAPI 3.1 contract and explicit KB scope types.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

/// Explicit authorization scope for KB search/tool execution.
///
/// Crucially distinguishes `Only(vec![])` (a disjoint intersection -> return empty locally with
/// ZERO outbound calls) from `AllVisible` (Knowledge Chat with no pinned subset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KbScope {
    Disabled,
    AllVisible,
    Only(Vec<Uuid>),
}

impl KbScope {
    /// Intersects an agent ceiling with an optional per-turn narrowing request.
    #[must_use]
    pub fn narrow(
        ceiling: &[Uuid],
        requested: Option<&[Uuid]>,
        allow_all_when_empty: bool,
    ) -> Self {
        match (ceiling.is_empty(), requested) {
            (false, Some(req)) if !req.is_empty() => {
                let intersected: Vec<Uuid> = req
                    .iter()
                    .copied()
                    .filter(|id| ceiling.contains(id))
                    .collect();
                Self::Only(intersected)
            }
            (false, _) => Self::Only(ceiling.to_vec()),
            (true, Some(req)) if !req.is_empty() => Self::Only(req.to_vec()),
            (true, _) if allow_all_when_empty => Self::AllVisible,
            (true, _) => Self::Disabled,
        }
    }
}

/// What an operator has to repair before the service can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbConfigProblem {
    /// The service does not know the API key.
    KeyRejected,
    /// The key is valid and may not do everything that is needed.
    KeyScopeMissing,
}

/// What the service says about our API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCheck {
    Accepted,
    Refused(KbConfigProblem),
    /// It did not answer, or with something else.
    Unknown,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteBackendStatus {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteBackendHealth {
    #[serde(default)]
    pub embedder: Option<RemoteBackendStatus>,
    #[serde(default)]
    pub ocr: Option<RemoteBackendStatus>,
    #[serde(default)]
    pub reranker: Option<RemoteBackendStatus>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteHealthResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub tier: String,
    #[serde(default)]
    pub backends: Option<RemoteBackendHealth>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFormatsResponse {
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub max_file_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteKbView {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteKbEnvelope {
    pub knowledge_base: RemoteKbView,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteIngestResponse {
    pub id: String,
    pub job_id: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub knowledge_base_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteJobView {
    pub id: String,
    #[serde(default)]
    pub document_id: Option<String>,
    pub status: String,
    #[serde(default)]
    pub step: Option<String>,
    #[serde(default)]
    pub step_current: Option<u32>,
    #[serde(default)]
    pub step_total: Option<u32>,
    #[serde(default)]
    pub progress: Option<f64>,
    #[serde(default)]
    pub eta_seconds: Option<f64>,
    #[serde(default)]
    pub attempt: Option<u32>,
    #[serde(default)]
    pub error: Option<String>,
}

/// What a job says about the document it works on, in the words `kb_documents` uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestOutcome {
    /// `indexing`, `ready` or `failed`.
    pub status: &'static str,
    /// Set exactly when the job failed.
    pub error_message: Option<String>,
}

/// The document status behind a job status. A word this version does not know counts as running, so
/// it is asked about again.
#[must_use]
fn document_status(job_status: &str) -> &'static str {
    match job_status {
        "success" | "succeeded" | "completed" | "ready" => "ready",
        "failed" | "cancelled" | "error" => "failed",
        _ => "indexing",
    }
}

impl IngestOutcome {
    /// What a job status means, with the reason the service gave when the job failed.
    #[must_use]
    pub fn new(job_status: &str, error: Option<&str>) -> Self {
        const MAX_ERROR_CHARS: usize = 500;
        let status = document_status(job_status);
        let error_message = (status == "failed").then(|| {
            error
                .map(str::trim)
                .filter(|error| !error.is_empty())
                .unwrap_or("The knowledge service could not index this document.")
                .chars()
                .take(MAX_ERROR_CHARS)
                .collect()
        });
        Self {
            status,
            error_message,
        }
    }
}

impl RemoteJobView {
    #[must_use]
    pub fn outcome(&self) -> IngestOutcome {
        IngestOutcome::new(&self.status, self.error.as_deref())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConfidenceDto {
    #[serde(default)]
    pub top_score: Option<f64>,
    #[serde(default)]
    pub score_kind: Option<String>,
    #[serde(default)]
    pub margin: Option<f64>,
    #[serde(default)]
    pub band: String,
    #[serde(default)]
    pub calibrated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteMultiVersionWarningDto {
    pub doc_key: String,
    #[serde(default)]
    pub document_ids: Vec<String>,
    #[serde(default)]
    pub versions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteTableRefDto {
    pub document_id: String,
    pub table_id: String,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteChunkDto {
    #[serde(default)]
    pub id: String,
    pub document_id: String,
    #[serde(default)]
    pub document_title: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub page: Option<i32>,
    #[serde(default)]
    pub section: Option<String>,
    #[serde(default)]
    pub similarity: Option<f64>,
    #[serde(default)]
    pub table_id: Option<String>,
    #[serde(default)]
    pub table_title: Option<String>,
    #[serde(default)]
    pub doc_key: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub effective_from: Option<String>,
    #[serde(default)]
    pub effective_to: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemotePageRangeDto {
    pub start: i32,
    pub end: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSearchRequest {
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_chunks: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_per_document: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub knowledge_base_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_range: Option<RemotePageRangeDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_history: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_score: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSearchResponse {
    #[serde(default)]
    pub chunks: Vec<RemoteChunkDto>,
    #[serde(default)]
    pub sources: Vec<Value>,
    #[serde(default)]
    pub tables: Vec<RemoteTableRefDto>,
    #[serde(default)]
    pub confidence: Option<RemoteConfidenceDto>,
    #[serde(default)]
    pub multi_version_warning: Vec<RemoteMultiVersionWarningDto>,
    #[serde(default)]
    pub degrades: Vec<Value>,
    #[serde(default)]
    pub context: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSectionDto {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub level: i32,
    #[serde(default)]
    pub path: Vec<String>,
    #[serde(default)]
    pub page_start: Option<i32>,
    #[serde(default)]
    pub page_end: Option<i32>,
    #[serde(default)]
    pub chunk_start: i32,
    #[serde(default)]
    pub chunk_end: i32,
    #[serde(default)]
    pub estimated_chars: i64,
    #[serde(default)]
    pub marker: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFigureDto {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub asset_key: Option<String>,
    #[serde(default)]
    pub page: Option<i32>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteStructureResponse {
    #[serde(default)]
    pub document_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub outline_version: Option<i32>,
    #[serde(default)]
    pub sections: Vec<RemoteSectionDto>,
    #[serde(default)]
    pub figures: Vec<RemoteFigureDto>,
    #[serde(default)]
    pub pages: Vec<Value>,
    #[serde(default)]
    pub estimated_chars: Option<i64>,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteContentRange {
    #[serde(default)]
    pub chunk_start: i32,
    #[serde(default)]
    pub chunk_end: i32,
    #[serde(default)]
    pub page_start: Option<i32>,
    #[serde(default)]
    pub page_end: Option<i32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteContentResponse {
    #[serde(default)]
    pub document_id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub range: Option<RemoteContentRange>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub refs: Vec<Value>,
    #[serde(default)]
    pub degrades: Vec<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteTableDto {
    pub id: String,
    #[serde(default)]
    pub document_id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub sheet: Option<String>,
    #[serde(default)]
    pub header: Vec<String>,
    #[serde(default)]
    pub manifest: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct RemoteTableQueryResult {
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default)]
    pub rows: Vec<Vec<Value>>,
    #[serde(default)]
    pub rows_matched: i64,
    #[serde(default)]
    pub excluded_derived_rows: i64,
    #[serde(default)]
    pub suppressed_groups: i64,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RemoteUploadOptions<'a> {
    pub filename: &'a str,
    pub bytes: &'a [u8],
    pub title: Option<&'a str>,
    pub knowledge_base_ids: &'a [String],
    pub external_ref: Option<&'a str>,
    pub doc_key: Option<&'a str>,
    pub version: Option<&'a str>,
    pub effective_from: Option<&'a str>,
    pub effective_to: Option<&'a str>,
    pub acl_principals: &'a [String],
    pub table_privacy: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub enum ContentSelector {
    Whole,
    Section(String),
    PageRange { start: i32, end: i32 },
    ChunkRange { start: i32, end: i32 },
    Cursor(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(status: &str, error: Option<&str>) -> RemoteJobView {
        RemoteJobView {
            id: "job".to_owned(),
            document_id: None,
            status: status.to_owned(),
            step: None,
            step_current: None,
            step_total: None,
            progress: None,
            eta_seconds: None,
            attempt: None,
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn only_a_failed_job_carries_a_message_and_it_always_has_one() {
        for (status, error, expected, message) in [
            ("succeeded", None, "ready", None),
            ("succeeded", Some("an earlier try"), "ready", None),
            ("queued", None, "indexing", None),
            ("running", Some("slow page"), "indexing", None),
            ("a_new_word", None, "indexing", None),
            ("failed", Some(" No text. "), "failed", Some("No text.")),
        ] {
            let outcome = job(status, error).outcome();
            assert_eq!(outcome.status, expected, "{status}");
            assert_eq!(outcome.error_message.as_deref(), message, "{status}");
        }
        for error in [None, Some("  ")] {
            assert!(job("cancelled", error).outcome().error_message.is_some());
        }
        let long = job("failed", Some(&"é".repeat(2_000))).outcome();
        assert_eq!(long.error_message.map(|m| m.chars().count()), Some(500));
    }
}
