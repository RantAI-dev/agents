//! One rule: may this person read this document now?
//!
//! Yes when the document and its knowledge base still exist, the KB access evaluator lets the person
//! view the base, and the document's ACL is open or names the person or one of their units. That is
//! the rule retrieval works by, so a person keeps a citation exactly as long as a search could still
//! find its source. An agent's own knowledge bases add nothing: retrieval through an agent is
//! narrowed to what the person who chats may view.

use std::collections::HashSet;

use agents_db::TenantTx;
use agents_kb::KbScope;
use agents_kernel::{ApiError, UserId};
use uuid::Uuid;

use super::retrieval::resolve_authorized_kb_scope;
use crate::routes_workspace::common::internal;

/// A document of one knowledge base: `(kb_id, doc_id)`.
pub(crate) type DocRef = (Uuid, Uuid);

/// SQL condition on `kb_documents`: the document's ACL is open, or lists one of the principals bound
/// to `param` (for example `"$3"`).
pub(crate) fn document_acl(param: &str) -> String {
    format!("(cardinality(acl_principals) = 0 OR acl_principals && {param}::text[])")
}

/// Which of `docs` the person may read now. One document query for the whole set; the KB evaluator
/// runs once for each distinct base.
pub(crate) async fn readable_documents(
    tx: &mut TenantTx<'_>,
    user: UserId,
    docs: &HashSet<DocRef>,
) -> Result<HashSet<DocRef>, ApiError> {
    let mut kb_ids: Vec<Uuid> = docs.iter().map(|(kb_id, _)| *kb_id).collect();
    kb_ids.sort_unstable();
    kb_ids.dedup();
    let scope = resolve_authorized_kb_scope(tx, user, &KbScope::Only(kb_ids)).await?;
    if scope.is_empty() {
        return Ok(HashSet::new());
    }
    let doc_ids: Vec<Uuid> = docs.iter().map(|(_, doc_id)| *doc_id).collect();
    let rows: Vec<DocRef> = sqlx::query_as(&format!(
        "SELECT kb_id, id FROM kb_documents \
         WHERE tenant_id = $1 AND kb_id = ANY($2) AND id = ANY($3) AND {}",
        document_acl("$4")
    ))
    .bind(tx.tenant_id().as_uuid())
    .bind(scope.all_local_ids())
    .bind(doc_ids)
    .bind(&scope.principals)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(rows.into_iter().filter(|doc| docs.contains(doc)).collect())
}
