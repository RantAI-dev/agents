//! Hybrid search over the `rantai-kb` service and the text stored here, for an authorized scope.

use std::collections::HashMap;

use agents_auth::sessions::{ActorRef, Principal};
use agents_kb::{
    KnowledgeError, RemoteConfidenceDto, RemoteMultiVersionWarningDto, RemotePageRangeDto,
    RemoteSearchRequest, RemoteTableRefDto,
};
use agents_kernel::ApiError;
use serde_json::{Value, json};
use uuid::Uuid;

use super::doc_access::document_acl;
use super::kb_evidence::persist_citation_evidence;
use super::retrieval::{AuthorizedKbScope, search_local_visible_kbs};
use super::service_notices::{safe_confidence, safe_degrades};
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx;
use crate::routes_workspace::common::{ChatCitationDto, internal};
use crate::routes_workspace::kb_citations::is_same;

/// A document to search in, by our id and, when the service holds it, by the service's.
#[derive(Debug, Clone)]
pub(crate) struct SearchedDocument {
    pub id: Uuid,
    pub external_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct HybridSearchOptions {
    pub query: String,
    pub limit: usize,
    pub max_per_document: Option<u32>,
    /// Search in these documents only.
    pub documents: Option<Vec<SearchedDocument>>,
    pub page_range: Option<RemotePageRangeDto>,
    pub section: Option<String>,
    pub as_of: Option<String>,
    pub include_history: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct HybridSearchResult {
    pub hits: Vec<ChatCitationDto>,
    pub confidence: Option<RemoteConfidenceDto>,
    pub degrades: Vec<Value>,
    pub multi_version_warning: Vec<RemoteMultiVersionWarningDto>,
    pub tables: Vec<RemoteTableRefDto>,
    pub backend: String,
    /// The service refused our API key, so nothing was searched there.
    pub is_refused: bool,
}

type RemoteDocs = HashMap<String, (Uuid, Uuid, String, String)>;

/// Our rows behind the service's document ids, for the documents this caller may read.
async fn readable_remote_docs(
    state: &AppState,
    principal: &Principal,
    scope: &AuthorizedKbScope,
    ext_ids: &[&str],
) -> Result<RemoteDocs, ApiError> {
    if ext_ids.is_empty() {
        return Ok(RemoteDocs::new());
    }
    let mut tx = tenant_tx(state, principal).await?;
    let rows: Vec<(String, Uuid, Uuid, String, String)> = sqlx::query_as(&format!(
        "SELECT external_doc_id, id, kb_id, title, filename FROM kb_documents \
         WHERE kb_id = ANY($1) AND external_doc_id = ANY($2) AND {}",
        document_acl("$3")
    ))
    .bind(scope.all_local_ids())
    .bind(ext_ids)
    .bind(&scope.principals)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(rows
        .into_iter()
        .map(|(ext, id, kb_id, title, filename)| (ext, (id, kb_id, title, filename)))
        .collect())
}

/// The part of a version warning that names documents the caller may read. With fewer than two of
/// them there is no conflict left to warn about, only a hint that another version exists.
fn readable_warning(
    warning: RemoteMultiVersionWarningDto,
    docs: &RemoteDocs,
) -> Option<RemoteMultiVersionWarningDto> {
    let readable: Vec<bool> = warning
        .document_ids
        .iter()
        .map(|id| docs.contains_key(id))
        .collect();
    if readable.iter().filter(|readable| **readable).count() < 2 {
        return None;
    }
    if readable.iter().all(|readable| *readable) {
        return Some(warning);
    }
    // Without one version for each document, the hidden one's version cannot be told apart.
    if warning.versions.len() != readable.len() {
        return None;
    }
    let keep = |values: Vec<String>| {
        values
            .into_iter()
            .zip(&readable)
            .filter_map(|(value, readable)| readable.then_some(value))
            .collect()
    };
    Some(RemoteMultiVersionWarningDto {
        doc_key: warning.doc_key,
        document_ids: keep(warning.document_ids),
        versions: keep(warning.versions),
    })
}

/// Runs authorized hybrid search across `rantai-kb` (for remote KBs) and PG18 FTS (for local KBs).
///
/// Guarantees ZERO outbound HTTP or DB queries when `scope.is_empty()`.
pub(crate) async fn hybrid_kb_search(
    state: &AppState,
    actor: &ActorRef,
    scope: &AuthorizedKbScope,
    opts: &HybridSearchOptions,
) -> Result<HybridSearchResult, ApiError> {
    // Helpers below take a session principal; they get the background one (no session).
    let principal = Principal::background(*actor);
    let query = opts.query.trim();
    if scope.is_empty() || query.is_empty() {
        return Ok(HybridSearchResult {
            backend: if state.rantai_kb.is_some() {
                "rantai_kb".to_owned()
            } else {
                "local".to_owned()
            },
            ..HybridSearchResult::default()
        });
    }
    let limit = opts.limit.clamp(1, 50);
    let mut remote_kb_ids = scope.remote_kb_ids();
    let remote_documents: Option<Vec<String>> = opts.documents.as_ref().map(|only| {
        only.iter()
            .filter_map(|document| document.external_id.clone())
            .collect()
    });
    // An empty list would mean every document to the service.
    if state.rantai_kb.is_some() && remote_documents.as_ref().is_some_and(Vec::is_empty) {
        remote_kb_ids.clear();
    }
    let local_kb_ids = scope.local_kb_ids();

    let mut out = HybridSearchResult {
        backend: if !remote_kb_ids.is_empty() && state.rantai_kb.is_some() {
            "rantai_kb".to_owned()
        } else {
            "local".to_owned()
        },
        ..HybridSearchResult::default()
    };

    let mut fallback_local_ids = local_kb_ids;
    if !remote_kb_ids.is_empty()
        && let Some(rkb) = state.rantai_kb.as_ref()
    {
        let remote_req = RemoteSearchRequest {
            query: query.to_owned(),
            max_chunks: Some(u32::try_from(limit).unwrap_or(10)),
            max_per_document: opts.max_per_document,
            knowledge_base_ids: Some(remote_kb_ids),
            document_ids: remote_documents,
            page_range: opts.page_range.clone(),
            section: opts.section.clone(),
            include_history: opts.include_history,
            as_of: opts.as_of.clone(),
            min_score: None,
        };
        match rkb.search(&remote_req, &scope.principals).await {
            Ok(resp) => {
                out.confidence = resp.confidence.map(safe_confidence);
                out.degrades = safe_degrades(&resp.degrades);

                // Map external document IDs back to local (doc_id, kb_id, title, filename) in one
                // short tenant-scoped SQL query. The answer is only as good as the principals the
                // service was given and the ACL it holds, so everything in it that names a document
                // passes our own ACL here: passages, tables and version warnings alike.
                let ext_ids: Vec<&str> = resp
                    .chunks
                    .iter()
                    .map(|chunk| chunk.document_id.as_str())
                    .chain(resp.tables.iter().map(|table| table.document_id.as_str()))
                    .chain(
                        resp.multi_version_warning
                            .iter()
                            .flat_map(|warning| warning.document_ids.iter().map(String::as_str)),
                    )
                    .collect();
                let doc_map = readable_remote_docs(state, &principal, scope, &ext_ids).await?;
                out.tables = resp
                    .tables
                    .into_iter()
                    .filter(|table| doc_map.contains_key(&table.document_id))
                    .collect();
                out.multi_version_warning = resp
                    .multi_version_warning
                    .into_iter()
                    .filter_map(|warning| readable_warning(warning, &doc_map))
                    .collect();
                for chunk in resp.chunks {
                    // A remote chunk with no local mapping must be DROPPED: fabricating a nil or
                    // first-KB UUID would attribute another collection's text to this tenant.
                    let Some((doc_id, kb_id, title, filename)) = doc_map.get(&chunk.document_id)
                    else {
                        continue;
                    };
                    let snippet: String = chunk
                        .content
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(360)
                        .collect();
                    let next_idx = u32::try_from(out.hits.len().saturating_add(1)).unwrap_or(1);
                    let hit = ChatCitationDto {
                        index: next_idx,
                        doc_id: *doc_id,
                        kb_id: *kb_id,
                        title: title.clone(),
                        filename: filename.clone(),
                        snippet,
                        page: chunk.page.unwrap_or(1).max(1),
                        score: chunk.similarity.unwrap_or(0.0),
                        evidence_id: None,
                        available: true,
                    };
                    if !out.hits.iter().any(|seen| is_same(seen, &hit)) {
                        out.hits.push(hit);
                    }
                }
            }
            Err(error) if error.is_unavailable() => {
                // Graceful degrade: record degrade notice and fall back to local PG search for
                // any text stored locally in those KBs.
                out.degrades.push(json!({
                    "component": "rantai_kb",
                    "reason": "upstream_unavailable_fell_back_to_local_fts"
                }));
                fallback_local_ids = scope.all_local_ids();
            }
            // Not an empty result: nobody can search until the key is repaired. Our stored text does
            // not stand in here either.
            Err(KnowledgeError::Forbidden) => {
                out.is_refused = true;
                out.degrades.push(json!({
                    "component": "rantai_kb",
                    "reason": "upstream_refused_our_key"
                }));
            }
            // The service answered, and the answer was no. Our stored text must not replace it.
            Err(_) => out.degrades.push(json!({
                "component": "rantai_kb",
                "reason": "upstream_gave_no_results"
            })),
        }
    } else if !remote_kb_ids.is_empty() {
        fallback_local_ids = scope.all_local_ids();
    }

    if !fallback_local_ids.is_empty() && out.hits.len() < limit {
        let remaining = limit.saturating_sub(out.hits.len());
        let local_documents: Option<Vec<Uuid>> = opts
            .documents
            .as_ref()
            .map(|only| only.iter().map(|document| document.id).collect());
        let mut tx = tenant_tx(state, &principal).await?;
        let local_hits = search_local_visible_kbs(
            &mut tx,
            &fallback_local_ids,
            &scope.principals,
            local_documents.as_deref(),
            query,
            remaining,
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        for mut hit in local_hits {
            hit.index = u32::try_from(out.hits.len().saturating_add(1)).unwrap_or(1);
            out.hits.push(hit);
        }
    }

    // Receipts are written once, after the whole result is assembled, so the REST search route and
    // the chat tool loop both hand out verifiable citations.
    persist_citation_evidence(state, &principal, &mut out.hits).await;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn docs(ids: &[&str]) -> RemoteDocs {
        ids.iter()
            .map(|id| {
                let row = (Uuid::nil(), Uuid::nil(), String::new(), String::new());
                ((*id).to_owned(), row)
            })
            .collect()
    }

    fn warning(ids: &[&str], versions: &[&str]) -> RemoteMultiVersionWarningDto {
        let owned = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
        RemoteMultiVersionWarningDto {
            doc_key: "policy".to_owned(),
            document_ids: owned(ids),
            versions: owned(versions),
        }
    }

    #[test]
    fn a_version_warning_never_hints_at_a_hidden_document() {
        let all = readable_warning(warning(&["a", "b"], &["1", "2"]), &docs(&["a", "b"]));
        assert_eq!(all.map(|w| w.versions.len()), Some(2));
        assert!(readable_warning(warning(&["a", "b"], &["1", "2"]), &docs(&["a"])).is_none());
        assert!(readable_warning(warning(&[], &["1", "2"]), &docs(&["a"])).is_none());

        let some = readable_warning(
            warning(&["a", "b", "c"], &["1", "2", "3"]),
            &docs(&["a", "c"]),
        );
        assert_eq!(
            some.map(|w| (w.document_ids, w.versions)),
            Some((
                vec!["a".to_owned(), "c".to_owned()],
                vec!["1".to_owned(), "3".to_owned()]
            ))
        );
        let loose = warning(&["a", "b", "c"], &["1", "2"]);
        assert!(readable_warning(loose, &docs(&["a", "c"])).is_none());
    }
}
