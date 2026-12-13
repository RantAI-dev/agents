//! Shared hybrid ranking, explicit KB scope resolution, and citation construction.

use agents_auth::sessions::ActorRef;
use agents_db::TenantTx;
use agents_db::rbac::OrgUnitStore;
use agents_kb::{DEFAULT_RRF_K, KbScope, rrf_merge};
use agents_kernel::{ApiError, UserId};
use uuid::Uuid;

use super::kb_grants::evaluate_kb_access;
use super::kb_local_reader::marked_page_at;
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx_for_actor;
use crate::routes_workspace::common::{ChatCitationDto, internal};

/// One authorized knowledge base visible to the current caller inside this tenant.
#[derive(Debug, Clone)]
pub(crate) struct AuthorizedKb {
    pub id: Uuid,
    pub external_kb_id: String,
    pub backend_kind: String,
}

/// Server-computed KB authorization scope + caller principals (`user:<id>`, `group:<org_unit>`).
///
/// Built once inside a short `TenantTx` and passed to both remote `rantai-kb` calls and
/// local PG18 FTS fallback so no outbound HTTP call ever holds a DB connection and no
/// caller-supplied header or tool argument can ever widen access.
#[derive(Debug, Clone, Default)]
pub(crate) struct AuthorizedKbScope {
    pub kbs: Vec<AuthorizedKb>,
    pub principals: Vec<String>,
}

impl AuthorizedKbScope {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.kbs.is_empty()
    }

    /// Drops every principal `ceiling` did not have.
    pub fn keep_principals_of(&mut self, ceiling: &Self) {
        self.principals
            .retain(|principal| ceiling.principals.contains(principal));
    }

    #[must_use]
    pub fn local_kb_ids(&self) -> Vec<Uuid> {
        self.kbs
            .iter()
            .filter(|kb| kb.backend_kind == "local")
            .map(|kb| kb.id)
            .collect()
    }

    #[must_use]
    pub fn all_local_ids(&self) -> Vec<Uuid> {
        self.kbs.iter().map(|kb| kb.id).collect()
    }

    #[must_use]
    pub fn remote_kb_ids(&self) -> Vec<String> {
        self.kbs
            .iter()
            .filter(|kb| kb.backend_kind == "rantai_kb")
            .map(|kb| kb.external_kb_id.clone())
            .collect()
    }
}

/// KBs the caller may read: owned, or reachable through a `user` / `org_unit` / `tenant` grant.
/// Every candidate is re-checked by the single KB access evaluator, so a feature gate or a
/// role/scope mismatch can never be bypassed by a stale grant row.
pub(super) async fn visible_kbs(
    tx: &mut TenantTx<'_>,
    user: UserId,
    ids: &[Uuid],
) -> Result<Vec<Uuid>, ApiError> {
    let units = OrgUnitStore::user_org_unit_ancestors(tx, user)
        .await
        .map_err(|_| internal())?;
    let candidates: Vec<Uuid> = sqlx::query_scalar(
        "SELECT k.id FROM knowledge_base_refs k \
         WHERE (cardinality($1::uuid[]) = 0 OR k.id = ANY($1)) \
           AND (k.owner_user_id = $2 OR EXISTS ( \
             SELECT 1 FROM resource_grants g \
             WHERE g.tenant_id = k.tenant_id AND g.resource_kind = 'kb' \
               AND g.resource_id = k.id \
               AND ((g.principal_kind = 'user' AND g.principal_id = $2) \
                    OR (g.principal_kind = 'org_unit' AND g.principal_id = ANY($3)) \
                    OR (g.principal_kind = 'tenant' AND g.principal_id = g.tenant_id)))) \
         ORDER BY k.id DESC",
    )
    .bind(ids)
    .bind(user.as_uuid())
    .bind(&units)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let mut visible = Vec::with_capacity(candidates.len());
    for id in candidates {
        if evaluate_kb_access(tx, user, id).await?.is_some() {
            visible.push(id);
        }
    }
    Ok(visible)
}

/// Resolves an explicit `KbScope` into visible KB UUIDs.
/// `Disabled` and `Only([])` ALWAYS return empty locally with ZERO SQL queries.
pub(crate) async fn visible_kbs_in_scope(
    tx: &mut TenantTx<'_>,
    user: UserId,
    scope: &KbScope,
) -> Result<Vec<Uuid>, ApiError> {
    match scope {
        KbScope::Disabled => Ok(Vec::new()),
        KbScope::AllVisible => visible_kbs(tx, user, &[]).await,
        KbScope::Only(ids) if ids.is_empty() => Ok(Vec::new()),
        KbScope::Only(ids) => visible_kbs(tx, user, ids).await,
    }
}

/// Computes canonical server-derived `X-KB-Principals` (`user:<id>` + `group:<org_unit>`).
pub(crate) async fn caller_kb_principals(
    tx: &mut TenantTx<'_>,
    user: UserId,
) -> Result<Vec<String>, ApiError> {
    let units = OrgUnitStore::user_org_unit_ancestors(tx, user)
        .await
        .map_err(|_| internal())?;
    let mut principals = Vec::with_capacity(units.len().saturating_add(1));
    principals.push(format!("user:{}", user.as_uuid()));
    for unit in units {
        principals.push(format!("group:{unit}"));
    }
    Ok(principals)
}

/// Computes the document-ACL principals `user:<id>` + `group:<org_unit>` for one caller.
///
/// A tenant mismatch yields no principals at all: the list becomes a serialized comparison key,
/// so computing it under the wrong tenant would silently widen (or void) every ACL check.
pub(crate) async fn caller_acl_principals(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
    user_id: UserId,
) -> Result<Vec<String>, ApiError> {
    if tenant_id != tx.tenant_id().as_uuid() {
        return Ok(Vec::new());
    }
    caller_kb_principals(tx, user_id).await
}

/// Resolves an explicit `KbScope` into an `AuthorizedKbScope` with KB metadata & caller principals.
pub(crate) async fn resolve_authorized_kb_scope(
    tx: &mut TenantTx<'_>,
    user: UserId,
    scope: &KbScope,
) -> Result<AuthorizedKbScope, ApiError> {
    let visible = visible_kbs_in_scope(tx, user, scope).await?;
    if visible.is_empty() {
        return Ok(AuthorizedKbScope::default());
    }
    let principals = caller_acl_principals(tx, tx.tenant_id().as_uuid(), user).await?;
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, external_kb_id, backend_kind \
         FROM knowledge_base_refs WHERE id = ANY($1) ORDER BY id DESC",
    )
    .bind(&visible)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let kbs = rows
        .into_iter()
        .map(|(id, external_kb_id, backend_kind)| AuthorizedKb {
            id,
            external_kb_id,
            backend_kind,
        })
        .collect();
    Ok(AuthorizedKbScope { kbs, principals })
}

/// What is left of `ceiling` right now.
///
/// A turn works out its scope once, when it starts, but it can run for minutes. Whatever reads
/// knowledge later in the turn asks here first, so a grant, a unit or a base that is gone counts at
/// once. Nothing is ever added: access given during the turn starts with the next one.
pub(crate) async fn current_scope(
    state: &AppState,
    actor: &ActorRef,
    ceiling: &AuthorizedKbScope,
) -> Result<AuthorizedKbScope, ApiError> {
    if ceiling.is_empty() {
        return Ok(AuthorizedKbScope::default());
    }
    let mut tx = tenant_tx_for_actor(state, actor).await?;
    let requested = KbScope::Only(ceiling.all_local_ids());
    let mut scope = resolve_authorized_kb_scope(&mut tx, actor.user_id, &requested).await?;
    tx.commit().await.map_err(|_| internal())?;
    scope.keep_principals_of(ceiling);
    Ok(scope)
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

/// Searches the text stored here in the `visible` bases, or in just the `documents` of them.
pub(crate) async fn search_local_visible_kbs(
    tx: &mut TenantTx<'_>,
    visible: &[Uuid],
    acl_principals: &[String],
    documents: Option<&[Uuid]>,
    query: &str,
    limit: usize,
) -> Result<Vec<ChatCitationDto>, ApiError> {
    if visible.is_empty() || query.trim().is_empty() {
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
              AND (cardinality(acl_principals) = 0 OR acl_principals && $5::text[])
              AND ($7::uuid[] IS NULL OR id = ANY($7))
              AND content_tsv @@ websearch_to_tsquery('simple', $3)
            ORDER BY ts_rank_cd(content_tsv, websearch_to_tsquery('simple', $3)) DESC, id
            LIMIT $6
         ), ARRAY(
            SELECT id FROM kb_documents
            WHERE tenant_id = $1 AND kb_id = ANY($2) AND status = 'ready'
              AND (cardinality(acl_principals) = 0 OR acl_principals && $5::text[])
              AND ($7::uuid[] IS NULL OR id = ANY($7))
              AND (title ILIKE $4 OR content_text ILIKE $4)
            ORDER BY (title ILIKE $4) DESC, id
            LIMIT $6
         )",
    )
    .bind(tenant)
    .bind(visible)
    .bind(query)
    .bind(pattern)
    .bind(acl_principals)
    .bind(probe_limit)
    .bind(documents)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    if lexical.len() < limit
        && let Some(or_query) = relaxed_or_tsquery(query)
    {
        let relaxed: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM kb_documents
             WHERE tenant_id = $1 AND kb_id = ANY($2) AND status = 'ready'
               AND (cardinality(acl_principals) = 0 OR acl_principals && $4::text[])
               AND ($6::uuid[] IS NULL OR id = ANY($6))
               AND content_tsv @@ to_tsquery('simple', $3)
             ORDER BY ts_rank_cd(content_tsv, to_tsquery('simple', $3)) DESC, id
             LIMIT $5",
        )
        .bind(tenant)
        .bind(visible)
        .bind(&or_query)
        .bind(acl_principals)
        .bind(probe_limit)
        .bind(documents)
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
           AND (cardinality(acl_principals) = 0 OR acl_principals && $4::text[])
         ORDER BY array_position($3, id)",
    )
    .bind(tenant)
    .bind(visible)
    .bind(ids)
    .bind(acl_principals)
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
                // `hybrid_kb_search` stamps this after the whole result is assembled.
                evidence_id: None,
                available: true,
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
    if let Some(page) = marked_page_at(text, page_count, center) {
        return (snippet.trim().to_owned(), page);
    }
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
