//! `KnowledgePort` delegating heavy multi-tenant document RAG exclusively to `rantai-kb` (M3).
//!
//! Lightweight `pgvector 0.8` hybrid probes for `conversation_search` and Auto-Agent routing stay
//! in `agents-db`; their I/O-free RRF merger and HNSW guardrails live in [`rrf`].

mod page_numbers;
pub mod rantai_kb;
pub mod rrf;
pub mod service;
pub mod types;

pub use rantai_kb::{
    CitationHit, InMemoryKnowledgeStub, KnowledgeError, KnowledgePort, KnowledgeSearchRequest,
    RantaiKbClient, restrict_to_authorized_kbs,
};
pub use rrf::{
    DEFAULT_RRF_K, PGVECTOR_HNSW_ITERATIVE_SCAN_SQL, PGVECTOR_HNSW_MAX_SCAN_TUPLES, RankedHit,
    rrf_merge,
};
pub use service::{KEY_SCOPES, RantaiKbService};
pub use types::{
    ContentSelector, IngestOutcome, KbConfigProblem, KbScope, KeyCheck, RemoteBackendHealth,
    RemoteBackendStatus, RemoteChunkDto, RemoteConfidenceDto, RemoteContentRange,
    RemoteContentResponse, RemoteFigureDto, RemoteFormatsResponse, RemoteHealthResponse,
    RemoteIngestResponse, RemoteJobView, RemoteKbView, RemoteMultiVersionWarningDto,
    RemotePageRangeDto, RemoteSearchRequest, RemoteSearchResponse, RemoteSectionDto,
    RemoteStructureResponse, RemoteTableDto, RemoteTableQueryResult, RemoteTableRefDto,
    RemoteUploadOptions,
};
