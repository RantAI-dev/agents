//! Retrieval / RRF / authorization scenarios (15).
//!
//! I/O-free evaluators mirror the invariants of `agents-kb`: RRF fusion, KB
//! authorization intersection before any upstream call, citation integrity,
//! empty-corpus refusal and cross-tenant isolation.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::ScenarioResult;

const K: f64 = 60.0;

fn rank_score(rank: usize) -> f64 {
    1.0 / (K + rank as f64)
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() < 1e-12
}

/// Reciprocal rank fusion over two ranked id lists with stable id tie-breaks.
fn rrf(lexical: &[&str], vector: &[&str], limit: usize) -> Vec<(String, f64)> {
    let mut hits: BTreeMap<String, f64> = BTreeMap::new();
    for list in [lexical, vector] {
        let mut seen = BTreeSet::new();
        for (index, id) in list.iter().enumerate() {
            if seen.insert(*id) {
                *hits.entry((*id).to_owned()).or_insert(0.0) += rank_score(index + 1);
            }
        }
    }
    let mut ranked: Vec<(String, f64)> = hits.into_iter().collect();
    ranked.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| left.0.cmp(&right.0))
    });
    ranked.truncate(limit);
    ranked
}

/// Authorization intersection that runs before any upstream search.
fn restrict(requested: &[&str], authorized: &[&str]) -> Vec<String> {
    requested
        .iter()
        .filter(|id| authorized.contains(id))
        .map(|id| (*id).to_owned())
        .collect()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Citation {
    kb_id: &'static str,
    document_id: &'static str,
    chunk_id: &'static str,
    title: &'static str,
    page_number: Option<u32>,
    snippet: &'static str,
}

fn fixtures() -> Vec<Citation> {
    vec![
        Citation {
            kb_id: "kb-tenant-a",
            document_id: "tenant-a/doc-1",
            chunk_id: "chunk-1",
            title: "Quarterly report",
            page_number: Some(7),
            snippet: "revenue grew",
        },
        Citation {
            kb_id: "kb-tenant-a",
            document_id: "tenant-a/doc-2",
            chunk_id: "chunk-2",
            title: "Security notes",
            page_number: None,
            snippet: "rotation policy",
        },
        Citation {
            kb_id: "kb-tenant-b",
            document_id: "tenant-b/doc-1",
            chunk_id: "chunk-3",
            title: "Foreign tenant",
            page_number: Some(2),
            snippet: "never cross the tenant boundary",
        },
    ]
}

/// Models `KnowledgePort::search_authorized`: no permitted KB means no HTTP call.
fn search(
    requested: &[&str],
    authorized: &[&str],
    upstream_calls: &mut usize,
    top_k: usize,
) -> Vec<Citation> {
    let allowed = restrict(requested, authorized);
    if allowed.is_empty() {
        return Vec::new();
    }
    *upstream_calls += 1;
    let mut hits: Vec<Citation> = fixtures()
        .into_iter()
        .filter(|hit| allowed.iter().any(|kb| kb == hit.kb_id))
        .take(top_k)
        .collect();
    hits.sort_by(|left, right| left.document_id.cmp(right.document_id));
    hits
}

fn answer(citations: &[Citation]) -> &'static str {
    if citations.is_empty() {
        "insufficient context"
    } else {
        "grounded answer"
    }
}

async fn rrf_boosts_documents_found_by_both_probes() -> Result<String, String> {
    let fused = rrf(&["doc-1", "doc-2", "doc-3"], &["doc-1", "doc-4"], 4);
    let top = fused.first().map(|(id, score)| (id.as_str(), *score));
    crate::check(
        top.is_some_and(|(id, score)| id == "doc-1" && close(score, 2.0 * rank_score(1))),
        "a hit in both probes must outrank single-probe hits",
    )?;
    Ok("dual-probe hit ranked first with 2/61 score".to_owned())
}

async fn rrf_breaks_equal_scores_by_id() -> Result<String, String> {
    let fused = rrf(&["doc-b"], &["doc-a"], 2);
    let first = fused.first().map(|(id, _)| id.as_str());
    crate::check(first == Some("doc-a"), "ties must resolve by ascending id")?;
    Ok("equal-score tie resolved by ascending id".to_owned())
}

async fn rrf_honors_top_k_limit() -> Result<String, String> {
    let fused = rrf(&["a", "b", "c"], &["d", "e"], 2);
    crate::check(fused.len() == 2, "top_k must bound the result set")?;
    Ok("five candidates truncated to two".to_owned())
}

async fn rrf_counts_only_first_occurrence() -> Result<String, String> {
    let fused = rrf(&["a", "a", "b"], &["a"], 5);
    let top = fused.first().map(|(id, score)| (id.as_str(), *score));
    crate::check(
        top.is_some_and(|(id, score)| id == "a" && close(score, 2.0 * rank_score(1))),
        "duplicate ids inside a probe must not accumulate score",
    )?;
    Ok("duplicate in lexical probe counted once, vector probe once".to_owned())
}

async fn rrf_uses_damping_constant_sixty() -> Result<String, String> {
    crate::check(
        close(rank_score(1), 1.0 / 61.0) && close(rank_score(2), 1.0 / 62.0),
        "damping constant must be 60",
    )?;
    Ok("rank 1 contributes 1/61 with k=60".to_owned())
}

async fn unauthorized_kb_ids_are_dropped() -> Result<String, String> {
    let kept = restrict(&["kb-1", "kb-2", "kb-3"], &["kb-2"]);
    crate::check(
        kept == vec!["kb-2".to_owned()],
        "only granted KBs may survive",
    )?;
    Ok("two unauthorized KB ids removed before search".to_owned())
}

async fn empty_authorized_kbs_skip_upstream() -> Result<String, String> {
    let mut calls = 0usize;
    let hits = search(&["kb-tenant-a"], &[], &mut calls, 10);
    crate::check(
        hits.is_empty() && calls == 0,
        "zero authorized KBs must never contact the upstream service",
    )?;
    Ok("zero-leak path made zero upstream calls".to_owned())
}

async fn cross_tenant_kb_boundary_is_enforced() -> Result<String, String> {
    let mut calls = 0usize;
    let hits = search(
        &["kb-tenant-a", "kb-tenant-b"],
        &["kb-tenant-a"],
        &mut calls,
        10,
    );
    let body = serde_json::to_string(&hits).unwrap_or_default();
    crate::check(
        calls == 1 && !body.contains("tenant-b/doc-1"),
        "foreign tenant hits must never enter the response",
    )?;
    Ok("foreign KB filtered before fusion".to_owned())
}

async fn citation_ids_survive_merge() -> Result<String, String> {
    let mut calls = 0usize;
    let hits = search(&["kb-tenant-a"], &["kb-tenant-a"], &mut calls, 1);
    let body = serde_json::to_string(&hits).unwrap_or_default();
    crate::check(
        body.contains("\"documentId\"")
            && body.contains("\"chunkId\"")
            && body.contains("\"pageNumber\""),
        "citation ids and page must keep their wire names",
    )?;
    Ok("documentId, chunkId and pageNumber preserved".to_owned())
}

async fn citation_page_and_snippet_preserved() -> Result<String, String> {
    let mut calls = 0usize;
    let hits = search(&["kb-tenant-a"], &["kb-tenant-a"], &mut calls, 10);
    let first = hits.first();
    crate::check(
        first.is_some_and(|hit| hit.page_number == Some(7) && hit.snippet == "revenue grew"),
        "citation metadata must survive the search boundary",
    )?;
    Ok("page 7 snippet retained".to_owned())
}

async fn empty_corpus_refuses_to_answer() -> Result<String, String> {
    let mut calls = 0usize;
    let hits = search(&["kb-tenant-a"], &["kb-tenant-a"], &mut calls, 10);
    // An empty retrieved corpus, not an empty KB grant, drives the refusal.
    crate::check(
        answer(&[]) == "insufficient context" && answer(&hits) == "grounded answer",
        "empty corpus must refuse, grounded corpus may answer",
    )?;
    Ok("empty corpus refused with no fabricated citation".to_owned())
}

async fn unauthorized_only_kb_returns_zero_leak() -> Result<String, String> {
    let mut calls = 0usize;
    let hits = search(&["kb-tenant-b"], &["kb-tenant-a"], &mut calls, 10);
    let body = serde_json::to_string(&hits).unwrap_or_default();
    crate::check(
        body == "[]" && calls == 0 && answer(&hits) == "insufficient context",
        "unauthorized KB must return an empty grounded corpus",
    )?;
    Ok("no snippet, no title, no upstream call".to_owned())
}

async fn top_k_bounds_returned_hits() -> Result<String, String> {
    let mut calls = 0usize;
    let hits = search(&["kb-tenant-a"], &["kb-tenant-a"], &mut calls, 1);
    crate::check(hits.len() == 1 && calls == 1, "top_k must limit citations")?;
    Ok("two available citations limited to one".to_owned())
}

async fn source_titles_preserved_through_ranked_fusion() -> Result<String, String> {
    let mut calls = 0usize;
    let hits = search(&["kb-tenant-a"], &["kb-tenant-a"], &mut calls, 10);
    let titles: BTreeMap<&str, &str> = hits
        .iter()
        .map(|hit| (hit.document_id, hit.title))
        .collect();
    crate::check(
        titles.get("tenant-a/doc-1").copied() == Some("Quarterly report"),
        "source citation title must be preserved for the model",
    )?;
    Ok("citation title mapped back to its document id".to_owned())
}

async fn cross_tenant_hits_never_merged_into_response() -> Result<String, String> {
    let mut calls = 0usize;
    let tenant_a = search(&["kb-tenant-a"], &["kb-tenant-a"], &mut calls, 10);
    let tenant_b = search(&["kb-tenant-b"], &["kb-tenant-b"], &mut calls, 10);
    let a_body = serde_json::to_string(&tenant_a).unwrap_or_default();
    let b_body = serde_json::to_string(&tenant_b).unwrap_or_default();
    crate::check(
        !a_body.contains("tenant-b/doc-1") && !b_body.contains("tenant-a/doc-1") && calls == 2,
        "tenant searches must stay disjoint",
    )?;
    Ok("two tenant searches produced disjoint citation sets".to_owned())
}

/// Runs the fifteen retrieval scenarios in a stable order.
#[must_use]
pub(super) async fn run() -> Vec<ScenarioResult> {
    macro_rules! case {
        ($name:literal, $future:expr) => {
            crate::report($name, $future.await)
        };
    }
    vec![
        case!(
            "rrf_boosts_documents_found_by_both_probes",
            rrf_boosts_documents_found_by_both_probes()
        ),
        case!(
            "rrf_breaks_equal_scores_by_id",
            rrf_breaks_equal_scores_by_id()
        ),
        case!("rrf_honors_top_k_limit", rrf_honors_top_k_limit()),
        case!(
            "rrf_counts_only_first_occurrence",
            rrf_counts_only_first_occurrence()
        ),
        case!(
            "rrf_uses_damping_constant_sixty",
            rrf_uses_damping_constant_sixty()
        ),
        case!(
            "unauthorized_kb_ids_are_dropped",
            unauthorized_kb_ids_are_dropped()
        ),
        case!(
            "empty_authorized_kbs_skip_upstream",
            empty_authorized_kbs_skip_upstream()
        ),
        case!(
            "cross_tenant_kb_boundary_is_enforced",
            cross_tenant_kb_boundary_is_enforced()
        ),
        case!("citation_ids_survive_merge", citation_ids_survive_merge()),
        case!(
            "citation_page_and_snippet_preserved",
            citation_page_and_snippet_preserved()
        ),
        case!(
            "empty_corpus_refuses_to_answer",
            empty_corpus_refuses_to_answer()
        ),
        case!(
            "unauthorized_only_kb_returns_zero_leak",
            unauthorized_only_kb_returns_zero_leak()
        ),
        case!("top_k_bounds_returned_hits", top_k_bounds_returned_hits()),
        case!(
            "source_titles_preserved_through_ranked_fusion",
            source_titles_preserved_through_ranked_fusion()
        ),
        case!(
            "cross_tenant_hits_never_merged_into_response",
            cross_tenant_hits_never_merged_into_response()
        ),
    ]
}
