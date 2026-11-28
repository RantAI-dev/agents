//! Pure Reciprocal Rank Fusion for the lightweight `pgvector 0.8` probes kept in `agents-db`.
//!
//! Blueprint §6.3: heavy document RAG stays in `rantai-kb`; `conversation_search` summaries and
//! Auto-Agent routing probes use Postgres FTS (`tsvector('simple', …)` + `pg_trgm`) fused with
//! `halfvec` HNSW results. This module is deliberately I/O-free so the fusion can be tested
//! without a database.

use std::collections::HashMap;

use uuid::Uuid;

/// Default RRF damping constant: a hit at rank 1 contributes `1 / 61` per list.
pub const DEFAULT_RRF_K: f64 = 60.0;

/// Guardrail from blueprint §6.3: let HNSW keep scanning after an approximate first pass.
pub const PGVECTOR_HNSW_ITERATIVE_SCAN_SQL: &str =
    "SET LOCAL hnsw.iterative_scan = 'relaxed_order'";

/// Guardrail from blueprint §6.3: hard upper bound on tuples a single HNSW probe may touch.
pub const PGVECTOR_HNSW_MAX_SCAN_TUPLES: u32 = 20_000;

/// One document after fusing the lexical and vector probes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RankedHit {
    pub id: Uuid,
    /// Sum of `1 / (k + rank)` over every probe the document appeared in.
    pub score: f64,
    /// One-based rank in the lexical (`tsvector` + `pg_trgm`) probe, if present.
    pub lexical_rank: Option<usize>,
    /// One-based rank in the `halfvec` HNSW probe, if present.
    pub vector_rank: Option<usize>,
}

/// Fuses two ranked ID lists with RRF: `score(d) = Σ 1 / (k + rank_probe(d))`.
///
/// A document appearing in both probes is boosted by construction. Only the first occurrence
/// of an ID in a probe counts, and equal scores are broken by ascending `Uuid` so callers get
/// a stable order across Postgres and Auto-Agent routing. A non-finite or non-positive `k`
/// falls back to [`DEFAULT_RRF_K`] instead of producing `NaN`/`inf` scores.
#[must_use]
pub fn rrf_merge(
    lexical_ids: &[Uuid],
    vector_ids: &[Uuid],
    k: f64,
    limit: usize,
) -> Vec<RankedHit> {
    if limit == 0 {
        return Vec::new();
    }
    let k = if k.is_finite() && k > 0.0 {
        k
    } else {
        DEFAULT_RRF_K
    };

    let mut hits: HashMap<Uuid, RankedHit> = HashMap::new();
    for (index, id) in lexical_ids.iter().enumerate() {
        let rank = index + 1;
        let hit = hits.entry(*id).or_insert(RankedHit {
            id: *id,
            score: 0.0,
            lexical_rank: None,
            vector_rank: None,
        });
        if hit.lexical_rank.is_none() {
            hit.lexical_rank = Some(rank);
            hit.score += 1.0 / (k + rank as f64);
        }
    }
    for (index, id) in vector_ids.iter().enumerate() {
        let rank = index + 1;
        let hit = hits.entry(*id).or_insert(RankedHit {
            id: *id,
            score: 0.0,
            lexical_rank: None,
            vector_rank: None,
        });
        if hit.vector_rank.is_none() {
            hit.vector_rank = Some(rank);
            hit.score += 1.0 / (k + rank as f64);
        }
    }

    let mut ranked: Vec<RankedHit> = hits.into_values().collect();
    ranked.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    ranked.truncate(limit);
    ranked
}
