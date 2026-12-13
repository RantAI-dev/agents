//! What `rantai-kb` says about itself next to an answer.
//!
//! Such a notice is free text from another service: it can name hosts, paths or other tenants'
//! data. Only words from the lists below are passed on, and everything else becomes one fixed
//! notice, so that the reader still learns that the answer may be incomplete.

use agents_kb::{RemoteBackendHealth, RemoteContentResponse, RemoteTableQueryResult};
use serde_json::{Value, json};

const COMPONENTS: &[&str] = &["rantai_kb", "embedder", "reranker", "ocr"];
const REASONS: &[&str] = &[
    "unavailable",
    "timeout",
    "queue_full",
    "embedder_unavailable",
    "reranker_unavailable",
    "ocr_unavailable",
];

fn known(value: &Value) -> Option<Value> {
    let listed = |value: &Value, list: &[&str]| {
        let word = value.as_str()?;
        list.contains(&word).then(|| word.to_owned())
    };
    if let Some(reason) = listed(value, REASONS) {
        return Some(Value::String(reason));
    }
    Some(json!({
        "component": listed(value.get("component")?, COMPONENTS)?,
        "reason": listed(value.get("reason")?, REASONS)?,
    }))
}

/// The notices this server knows, and at most one for all the others.
pub(crate) fn safe_degrades(raw: &[Value]) -> Vec<Value> {
    let mut safe: Vec<Value> = raw.iter().filter_map(known).collect();
    safe.dedup();
    if raw.iter().any(|value| known(value).is_none()) {
        safe.push(json!({ "component": "rantai_kb", "reason": "degraded" }));
    }
    safe
}

/// A read document without the service's own words.
pub(crate) fn safe_content(mut content: RemoteContentResponse) -> RemoteContentResponse {
    content.degrades = safe_degrades(&content.degrades);
    content
}

/// A table result without the service's own words.
pub(crate) fn safe_table_result(mut result: RemoteTableQueryResult) -> RemoteTableQueryResult {
    if !result.warnings.is_empty() {
        result.warnings = vec!["The knowledge service reported a limit of this result.".to_owned()];
    }
    result
}

/// The state of each part, without the reason for it.
pub(crate) fn safe_backends(mut backends: RemoteBackendHealth) -> RemoteBackendHealth {
    for part in [
        &mut backends.embedder,
        &mut backends.ocr,
        &mut backends.reranker,
    ]
    .into_iter()
    .flatten()
    {
        part.detail = None;
    }
    backends
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_the_service_wrote_itself_gets_through() {
        let secret = "http://10.0.0.7 key";
        let result = safe_table_result(RemoteTableQueryResult {
            warnings: vec![secret.to_owned(), secret.to_owned()],
            ..RemoteTableQueryResult::default()
        });
        assert_eq!(result.warnings.len(), 1);
        assert!(!format!("{result:?}").contains("10.0.0.7"));
        assert!(
            safe_table_result(RemoteTableQueryResult::default())
                .warnings
                .is_empty()
        );

        let part = agents_kb::RemoteBackendStatus {
            state: "unavailable".to_owned(),
            detail: Some(secret.to_owned()),
        };
        let health = safe_backends(RemoteBackendHealth {
            reranker: Some(part),
            ..RemoteBackendHealth::default()
        });
        let shown = format!("{health:?}");
        assert!(
            shown.contains("unavailable") && !shown.contains(secret),
            "{shown}"
        );
        assert_eq!(safe_degrades(&[]), Vec::<Value>::new());
    }
}
