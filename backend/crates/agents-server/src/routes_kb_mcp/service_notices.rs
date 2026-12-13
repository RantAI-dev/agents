//! What `rantai-kb` says about itself next to an answer.
//!
//! Such a text is written by another service: it can name hosts, paths or other tenants' data. Only
//! words from the lists below are passed on. A notice that is not listed becomes one fixed notice,
//! so that the reader still learns that the answer may be incomplete. What a document itself says,
//! such as its title or its captions, is the reader's to see and stays.

use agents_kb::{
    RemoteBackendHealth, RemoteConfidenceDto, RemoteContentResponse, RemoteHealthResponse,
    RemoteStructureResponse, RemoteTableDto, RemoteTableQueryResult,
};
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

const UNKNOWN: &str = "unknown";
const BANDS: &[&str] = &["high", "medium", "med", "low", "none", "no_answer"];
const SCORE_KINDS: &[&str] = &[
    "cosine",
    "similarity",
    "rerank",
    "reranker",
    "rrf",
    "hybrid",
    "bm25",
];
const STATES: &[&str] = &["ready", "degraded", "unavailable", "disabled"];
const FIGURE_KINDS: &[&str] = &[
    "figure", "image", "picture", "photo", "chart", "diagram", "table", "map", "formula",
];
const COLUMN_TYPES: &[&str] = &[
    "text",
    "string",
    "str",
    "varchar",
    "int",
    "integer",
    "bigint",
    "float",
    "double",
    "real",
    "decimal",
    "number",
    "numeric",
    "bool",
    "boolean",
    "date",
    "datetime",
    "time",
    "timestamp",
    "currency",
    "percent",
];

/// The listed word that `text` is, whatever its case.
fn listed_word(text: &str, list: &[&str]) -> Option<String> {
    let word = text.trim().to_lowercase();
    list.contains(&word.as_str()).then_some(word)
}

/// A single word, for names whose list only the service knows. It has no room for an address, a path
/// or a sentence.
fn plain_word(text: &str) -> Option<String> {
    let plain = (1..=32).contains(&text.len())
        && text
            .chars()
            .all(|letter| letter.is_ascii_alphabetic() || matches!(letter, '_' | '-'));
    plain.then(|| text.to_owned())
}

/// `1.4.0` of `1.4.0-build at host`. An address has four numbers and is none.
fn plain_version(text: &str) -> Option<String> {
    let number = text.split(['-', '+', ' ']).next()?;
    let digits = number.strip_prefix('v').unwrap_or(number);
    let parts: Vec<&str> = digits.split('.').collect();
    let plain = (2..=3).contains(&parts.len())
        && parts.iter().all(|part| {
            (1..=6).contains(&part.len()) && part.chars().all(|digit| digit.is_ascii_digit())
        });
    plain.then(|| number.to_owned())
}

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

/// How sure the service is, in the words this server knows.
pub(crate) fn safe_confidence(mut confidence: RemoteConfidenceDto) -> RemoteConfidenceDto {
    confidence.band = listed_word(&confidence.band, BANDS).unwrap_or_else(|| UNKNOWN.to_owned());
    confidence.score_kind = confidence
        .score_kind
        .and_then(|kind| listed_word(&kind, SCORE_KINDS));
    confidence
}

/// The health of the service: the state of each part, without the reason for it.
pub(crate) fn safe_health(mut health: RemoteHealthResponse) -> RemoteHealthResponse {
    let or_unknown = |word: Option<String>| word.unwrap_or_else(|| UNKNOWN.to_owned());
    health.version = or_unknown(plain_version(&health.version));
    health.tier = or_unknown(plain_word(&health.tier));
    health.backends = health.backends.map(safe_backends);
    health
}

fn safe_backends(mut backends: RemoteBackendHealth) -> RemoteBackendHealth {
    for part in [
        &mut backends.embedder,
        &mut backends.ocr,
        &mut backends.reranker,
    ]
    .into_iter()
    .flatten()
    {
        part.detail = None;
        part.state = listed_word(&part.state, STATES).unwrap_or_else(|| UNKNOWN.to_owned());
    }
    backends
}

/// The outline of a document. Where the service keeps a figure is its own matter.
pub(crate) fn safe_structure(mut structure: RemoteStructureResponse) -> RemoteStructureResponse {
    for figure in &mut structure.figures {
        figure.asset_key = None;
        figure.kind = figure
            .kind
            .take()
            .and_then(|kind| listed_word(&kind, FIGURE_KINDS));
    }
    structure.pages = structure.pages.iter().filter_map(safe_page).collect();
    structure
}

/// The numbers of a page, such as its position and its length.
fn safe_page(page: &Value) -> Option<Value> {
    if page.is_number() {
        return Some(page.clone());
    }
    let numbers = page
        .as_object()?
        .iter()
        .filter(|(name, value)| {
            plain_word(name).is_some() && (value.is_number() || value.is_boolean())
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    Some(Value::Object(numbers))
}

fn first_text<'a>(value: &'a Value, names: &[&str]) -> Option<&'a str> {
    names
        .iter()
        .find_map(|name| value.get(name).and_then(Value::as_str))
}

/// Tables with the two things of their manifest that a reader uses: the columns and how many rows.
pub(crate) fn safe_tables(mut tables: Vec<RemoteTableDto>) -> Vec<RemoteTableDto> {
    for table in &mut tables {
        table.manifest = table.manifest.as_ref().map(safe_manifest);
    }
    tables
}

fn safe_manifest(manifest: &Value) -> Value {
    let mut safe = serde_json::Map::new();
    if let Some(columns) = manifest.get("columns").and_then(Value::as_array) {
        // Columns are matched to the header by position, so none is left out.
        let columns = columns.iter().map(|column| {
            if column.is_string() {
                return column.clone();
            }
            let kind = first_text(column, &["type", "dtype", "kind"]);
            json!({
                "name": first_text(column, &["name", "column", "key"]),
                "type": kind.and_then(|kind| listed_word(kind, COLUMN_TYPES)),
            })
        });
        safe.insert("columns".to_owned(), columns.collect());
    }
    let rows = ["row_count", "rowCount", "rows"]
        .iter()
        .find_map(|name| manifest.get(name).filter(|rows| rows.is_number()));
    if let Some(rows) = rows {
        safe.insert("rowCount".to_owned(), rows.clone());
    }
    Value::Object(safe)
}

/// The people, places and things of a document and how they relate, and nothing else of the answer.
pub(crate) fn safe_intelligence(raw: &Value) -> Value {
    let kind = |item: &Value| first_text(item, &["type"]).and_then(plain_word);
    let items = |name: &str, shape: &dyn Fn(&Value) -> Option<Value>| -> Vec<Value> {
        let items = raw.get(name).and_then(Value::as_array);
        items.into_iter().flatten().filter_map(shape).collect()
    };
    json!({
        "entities": items("entities", &|item| {
            Some(json!({ "name": first_text(item, &["name"])?, "type": kind(item) }))
        }),
        "relations": items("relations", &|item| {
            Some(json!({
                "source": first_text(item, &["source"])?,
                "target": first_text(item, &["target"])?,
                "type": kind(item),
            }))
        }),
    })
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

    #[test]
    fn a_version_is_told_from_an_address() {
        for (text, expected) in [
            ("1.4.0", Some("1.4.0")),
            ("v0.9", Some("v0.9")),
            ("1.4.0-rc1 at kb.internal", Some("1.4.0")),
            ("10.0.0.7", None),
            ("kb.internal", None),
            ("", None),
        ] {
            assert_eq!(plain_version(text).as_deref(), expected, "{text}");
        }
    }
}
