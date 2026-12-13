//! What a stored citation may still show.
//!
//! A saved answer keeps its text, but the title, file name and passage of a source belong to the
//! document. Each time a citation leaves the server it is checked again with the rule retrieval uses
//! ([`readable_documents`]); a source the reader lost, or that is gone, keeps only its number and
//! ids. Nothing is changed where the citation is stored, so access that comes back shows it again.

use std::collections::HashSet;

use agents_auth::sessions::ActorRef;
use agents_db::TenantTx;
use agents_kernel::{ApiError, UserId};
use serde_json::Value;

use super::common::{ChatCitationDto, internal};
use crate::AppState;
use crate::routes_kb_mcp::doc_access::{DocRef, readable_documents};
use crate::routes_prisms_billing::shared::tenant_tx_for_actor;

impl ChatCitationDto {
    fn source(&self) -> DocRef {
        (self.kb_id, self.doc_id)
    }

    /// Takes back everything that comes from the document. The number stays, because the answer's
    /// text refers to it.
    fn withhold(&mut self) {
        self.available = false;
        self.title.clear();
        self.filename.clear();
        self.snippet.clear();
        self.score = 0.0;
        self.evidence_id = None;
    }

    fn settle(&mut self, readable: &HashSet<DocRef>) {
        if readable.contains(&self.source()) {
            self.available = true;
        } else {
            self.withhold();
        }
    }
}

/// Settles every citation of one response with one check.
pub(super) async fn settle_citations(
    tx: &mut TenantTx<'_>,
    user: UserId,
    citations: &mut [&mut ChatCitationDto],
) -> Result<(), ApiError> {
    let sources = citations.iter().map(|cite| cite.source()).collect();
    let readable = readable_documents(tx, user, &sources).await?;
    for cite in citations {
        cite.settle(&readable);
    }
    Ok(())
}

/// Settles the citations of an answer that is about to be shown. Access that cannot be checked
/// counts as lost.
pub(super) async fn settled_for_display(
    state: &AppState,
    actor: &ActorRef,
    citations: &[ChatCitationDto],
) -> Vec<ChatCitationDto> {
    let mut shown = citations.to_vec();
    if shown.is_empty() {
        return shown;
    }
    let checked = async {
        let mut tx = tenant_tx_for_actor(state, actor).await?;
        let mut refs: Vec<&mut ChatCitationDto> = shown.iter_mut().collect();
        settle_citations(&mut tx, actor.user_id, &mut refs).await?;
        tx.commit().await.map_err(|_| internal())
    }
    .await;
    if checked.is_err() {
        shown.iter_mut().for_each(ChatCitationDto::withhold);
    }
    shown
}

/// The citation `value` is, if it is one. The cheap look at the keys keeps a large tool output from
/// being decoded at every level.
pub(super) fn as_citation(value: &Value) -> Option<ChatCitationDto> {
    let fields = value.as_object()?;
    if !["docId", "kbId", "snippet"]
        .iter()
        .all(|key| fields.contains_key(*key))
    {
        return None;
    }
    serde_json::from_value(value.clone()).ok()
}

/// The documents that the citations inside `value` name.
pub(crate) fn collect_sources(value: &Value, sources: &mut HashSet<DocRef>) {
    if let Some(cite) = as_citation(value) {
        sources.insert(cite.source());
        return;
    }
    match value {
        Value::Array(items) => items.iter().for_each(|item| collect_sources(item, sources)),
        Value::Object(fields) => fields
            .values()
            .for_each(|item| collect_sources(item, sources)),
        _ => {}
    }
}

fn settle_value(value: &mut Value, readable: &HashSet<DocRef>) {
    if let Some(mut cite) = as_citation(value) {
        // A copy that was withheld before it was stored has nothing left to show.
        if cite.available {
            cite.settle(readable);
        }
        *value = serde_json::to_value(cite).unwrap_or(Value::Null);
        return;
    }
    match value {
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| settle_value(item, readable)),
        Value::Object(fields) => {
            // A pipeline's search step repeats its first passage as `summary`.
            let first_is_lost = fields
                .get("hits")
                .and_then(|hits| hits.get(0))
                .and_then(as_citation)
                .is_some_and(|cite| !readable.contains(&cite.source()));
            if first_is_lost && let Some(summary) = fields.get_mut("summary") {
                *summary = Value::String(String::new());
            }
            fields
                .values_mut()
                .for_each(|item| settle_value(item, readable));
        }
        _ => {}
    }
}

/// Settles the citations inside stored JSON (a run's frames, a pipeline step's output), wherever in
/// it they are.
pub(crate) async fn settle_citations_in_json(
    tx: &mut TenantTx<'_>,
    user: UserId,
    values: &mut [&mut Value],
) -> Result<(), ApiError> {
    let mut sources = HashSet::new();
    for value in values.iter() {
        collect_sources(value, &mut sources);
    }
    if sources.is_empty() {
        return Ok(());
    }
    let readable = readable_documents(tx, user, &sources).await?;
    for value in values {
        settle_value(value, &readable);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    fn cite(index: u32) -> ChatCitationDto {
        ChatCitationDto {
            index,
            doc_id: Uuid::now_v7(),
            kb_id: Uuid::now_v7(),
            title: "Plan".to_owned(),
            filename: "plan.md".to_owned(),
            snippet: "secret".to_owned(),
            page: 4,
            score: 0.5,
            evidence_id: Some(Uuid::now_v7()),
            available: true,
        }
    }

    #[test]
    fn a_lost_source_keeps_its_number_and_ids_only() {
        let (kept, mut lost) = (cite(1), cite(2));
        let before = lost.clone();
        lost.settle(&HashSet::from([kept.source()]));
        assert!(!lost.available);
        assert_eq!(
            (lost.title, lost.filename, lost.snippet),
            (String::new(), String::new(), String::new())
        );
        assert_eq!((lost.score, lost.evidence_id), (0.0, None));
        assert_eq!(
            (lost.index, lost.page, lost.kb_id, lost.doc_id),
            (2, 4, before.kb_id, before.doc_id)
        );
    }

    #[test]
    fn stored_json_cannot_claim_access_and_a_withheld_copy_stays_withheld() {
        let (kept, lost, mut withheld) = (cite(1), cite(2), cite(3));
        withheld.withhold();
        let readable = HashSet::from([kept.source(), withheld.source()]);
        let mut value = json!({
            "stepped": { "hits": [lost, kept], "summary": "secret", "query": "q" },
            "copies": [withheld],
        });
        settle_value(&mut value, &readable);
        assert_eq!(value.pointer("/stepped/summary"), Some(&json!("")));
        assert_eq!(value.pointer("/stepped/query"), Some(&json!("q")));
        let available: Vec<_> = ["/stepped/hits/0", "/stepped/hits/1", "/copies/0"]
            .iter()
            .filter_map(|at| value.pointer(&format!("{at}/available"))?.as_bool())
            .collect();
        assert_eq!(available, [false, true, false]);
        assert_eq!(value.pointer("/stepped/hits/0/snippet"), Some(&json!("")));
        assert_eq!(
            value.pointer("/stepped/hits/1/snippet"),
            Some(&json!("secret"))
        );
    }
}
