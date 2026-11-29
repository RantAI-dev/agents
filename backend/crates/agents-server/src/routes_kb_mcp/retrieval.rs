//! Shared hybrid ranking and citation construction for search and grounded chat.

use agents_db::TenantTx;
use agents_kb::{DEFAULT_RRF_K, rrf_merge};
use agents_kernel::{ApiError, UserId};
use uuid::Uuid;

use super::visible_resource_ids;
use crate::routes_workspace::common::{ChatCitationDto, internal};

pub(super) async fn visible_kbs(
    tx: &mut TenantTx<'_>,
    user: UserId,
    ids: &[Uuid],
) -> Result<Vec<Uuid>, ApiError> {
    visible_resource_ids(tx, user, "kb", "kb", ids).await
}

#[derive(sqlx::FromRow)]
struct CitationRow {
    id: Uuid,
    kb_id: Uuid,
    title: String,
    filename: String,
    content_text: String,
    page_count: i32,
}

const STOPWORDS: &[&str] = &[
    "a",
    "an",
    "and",
    "are",
    "as",
    "at",
    "be",
    "by",
    "can",
    "do",
    "does",
    "for",
    "from",
    "how",
    "in",
    "is",
    "it",
    "of",
    "on",
    "or",
    "our",
    "that",
    "the",
    "this",
    "to",
    "what",
    "when",
    "where",
    "which",
    "who",
    "why",
    "with",
    "apa",
    "apakah",
    "bagaimana",
    "berapa",
    "bisa",
    "dan",
    "dari",
    "di",
    "itu",
    "ini",
    "ke",
    "mana",
    "siapa",
    "untuk",
    "yang",
];

/// Builds a safe Postgres OR `tsquery` (`term1 | term2 | ...`) from non-stopword alphanumeric
/// tokens so natural-language chat questions match documents even without exact full-sentence AND.
fn relaxed_or_tsquery(query: &str) -> Option<String> {
    let mut terms: Vec<String> = Vec::new();
    for raw in query.split(|ch: char| !ch.is_alphanumeric()) {
        let token = raw.to_ascii_lowercase();
        if token.len() < 3 || STOPWORDS.contains(&token.as_str()) || terms.contains(&token) {
            continue;
        }
        terms.push(token);
        if terms.len() >= 10 {
            break;
        }
    }
    (!terms.is_empty()).then(|| terms.join(" | "))
}

pub(crate) async fn search_documents(
    tx: &mut TenantTx<'_>,
    user: UserId,
    query: &str,
    ids: &[Uuid],
    limit: usize,
) -> Result<Vec<ChatCitationDto>, ApiError> {
    let visible = visible_kbs(tx, user, ids).await?;
    if visible.is_empty() {
        return Ok(Vec::new());
    }
    let tenant = tx.tenant_id().as_uuid();
    let probe_limit = i64::try_from(limit.saturating_mul(4)).map_err(|_| internal())?;
    let literal = query
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let pattern = format!("%{literal}%");
    let (mut lexical, substring): (Vec<Uuid>, Vec<Uuid>) = sqlx::query_as(
        "SELECT ARRAY(
            SELECT id FROM kb_documents
            WHERE tenant_id = $1 AND kb_id = ANY($2) AND status = 'ready'
              AND content_tsv @@ websearch_to_tsquery('simple', $3)
            ORDER BY ts_rank_cd(content_tsv, websearch_to_tsquery('simple', $3)) DESC, id
            LIMIT $5
         ), ARRAY(
            SELECT id FROM kb_documents
            WHERE tenant_id = $1 AND kb_id = ANY($2) AND status = 'ready'
              AND (title ILIKE $4 OR content_text ILIKE $4)
            ORDER BY (title ILIKE $4) DESC, id
            LIMIT $5
         )",
    )
    .bind(tenant)
    .bind(&visible)
    .bind(query)
    .bind(pattern)
    .bind(probe_limit)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    if lexical.len() < limit
        && let Some(or_query) = relaxed_or_tsquery(query)
    {
        let relaxed: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM kb_documents
             WHERE tenant_id = $1 AND kb_id = ANY($2) AND status = 'ready'
               AND content_tsv @@ to_tsquery('simple', $3)
             ORDER BY ts_rank_cd(content_tsv, to_tsquery('simple', $3)) DESC, id
             LIMIT $4",
        )
        .bind(tenant)
        .bind(&visible)
        .bind(&or_query)
        .bind(probe_limit)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        for doc_id in relaxed {
            if !lexical.contains(&doc_id) {
                lexical.push(doc_id);
            }
        }
    }
    let ranked = rrf_merge(&lexical, &substring, DEFAULT_RRF_K, limit);
    let ids: Vec<_> = ranked.iter().map(|hit| hit.id).collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<CitationRow> = sqlx::query_as(
        "SELECT id, kb_id, title, filename, content_text, page_count FROM kb_documents
         WHERE tenant_id = $1 AND kb_id = ANY($2) AND id = ANY($3) AND status = 'ready'
         ORDER BY array_position($3, id)",
    )
    .bind(tenant)
    .bind(visible)
    .bind(ids)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let phrase = query.to_lowercase();
    let terms: Vec<_> = phrase
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|term| !term.is_empty())
        .collect();
    Ok(rows
        .into_iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let hit = ranked.iter().find(|hit| hit.id == row.id)?;
            let (snippet, page) =
                snippet_and_page(&row.content_text, &phrase, &terms, row.page_count);
            Some(ChatCitationDto {
                index: u32::try_from(index + 1).ok()?,
                doc_id: row.id,
                kb_id: row.kb_id,
                title: row.title,
                filename: row.filename,
                snippet,
                page,
                score: hit.score,
            })
        })
        .collect())
}

fn snippet_and_page(text: &str, phrase: &str, terms: &[&str], page_count: i32) -> (String, i32) {
    const WIDTH: usize = 240;
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = clean.to_lowercase();
    let offset = terms
        .iter()
        .filter_map(|term| lower.find(term))
        .min()
        .or_else(|| lower.find(phrase))
        .unwrap_or(0);
    let mut bytes = 0;
    let center = clean
        .chars()
        .take_while(|ch| {
            let before = bytes;
            bytes += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
            before < offset
        })
        .count();
    let count = clean.chars().count();
    let start = center
        .saturating_sub(WIDTH / 2)
        .min(count.saturating_sub(WIDTH));
    let snippet: String = clean.chars().skip(start).take(WIDTH).collect();
    let page = (center as u64 * u64::try_from(page_count).unwrap_or(1))
        / u64::try_from(count.max(1)).unwrap_or(1)
        + 1;
    (
        snippet.trim().to_owned(),
        i32::try_from(page)
            .unwrap_or(page_count)
            .clamp(1, page_count),
    )
}
