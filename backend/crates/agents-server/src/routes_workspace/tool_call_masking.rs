//! The organization's input rules applied to tool calls: what the model writes into one, and the
//! JSON a tool hands back to it.

use agents_guard::CompiledPolicy;
use chrono::DateTime;
use serde_json::Value;
use uuid::Uuid;

use super::chat_guard::mask_history_message;

/// The free text a model puts in a knowledge search, table query or pipeline input. It leaves for a
/// search or embedding provider, and the model may have read the original in a document.
pub(super) fn mask_search_args(rules: &CompiledPolicy, tool: &str, args: &mut Value) {
    for key in ["query", "section", "input"] {
        if let Some(value) = args.get_mut(key) {
            if tool == "kb_query_table" {
                mask_table_query(rules, value);
            } else {
                mask_input_json(rules, value);
            }
        }
    }
}

/// What the transcript records for a call; an empty argument string is not valid JSON.
pub(super) fn transcript_arguments(rules: Option<&CompiledPolicy>, raw: &str) -> String {
    match rules {
        _ if raw.trim().is_empty() => "{}".to_owned(),
        Some(rules) => mask_call_arguments(rules, raw),
        None => raw.to_owned(),
    }
}

/// Applies the input rules to every text and number in a JSON value about to leave for a model or a
/// search provider.
pub(super) fn mask_input_json(policy: &CompiledPolicy, value: &mut Value) {
    mask_json(policy, value, "");
}

/// Fixed words in a table query, as the tool description lists them.
const TABLE_QUERY_WORDS: [&str; 17] = [
    "sum",
    "avg",
    "min",
    "max",
    "count",
    "count_distinct",
    "=",
    "!=",
    ">",
    ">=",
    "<",
    "<=",
    "contains",
    "in",
    "between",
    "asc",
    "desc",
];

/// The largest `limit` the tool accepts; a bigger number there is not a limit.
const MAX_TABLE_ROWS: u64 = 500;

/// `mask_input_json` for a `kb_query_table` query. The table's own column names, the fixed words and
/// the row limit stay: masking one breaks the query and hides nothing from the service that holds
/// the table. Everything else is the model's text, including an alias (`as`) and a sort by it.
fn mask_table_query(policy: &CompiledPolicy, query: &mut Value) {
    let Some(parts) = query.as_object_mut() else {
        return mask_input_json(policy, query);
    };
    let aliases: Vec<String> = parts
        .get("select")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("as").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    for (part, value) in parts.iter_mut() {
        match (part.as_str(), value) {
            ("limit", Value::Number(rows))
                if rows.as_u64().is_some_and(|n| n <= MAX_TABLE_ROWS) => {}
            ("group_by", Value::Array(columns)) => columns
                .iter_mut()
                .filter(|column| !column.is_string())
                .for_each(|column| mask_input_json(policy, column)),
            ("select" | "filter" | "order_by", Value::Array(items)) => {
                for item in items {
                    let Some(fields) = item.as_object_mut() else {
                        mask_input_json(policy, item);
                        continue;
                    };
                    for (field, value) in fields.iter_mut() {
                        let keep = value.as_str().is_some_and(|text| match field.as_str() {
                            "column" => true,
                            "key" => !aliases.iter().any(|alias| alias == text),
                            "op" | "agg" | "dir" => TABLE_QUERY_WORDS.contains(&text),
                            _ => false,
                        });
                        if !keep {
                            mask_input_json(policy, value);
                        }
                    }
                }
            }
            (_, value) => mask_input_json(policy, value),
        }
    }
}

/// A tool call's arguments as they go back to the model in the transcript. The model may have copied
/// them from a document, and the next request can go to another provider.
fn mask_call_arguments(policy: &CompiledPolicy, raw: &str) -> String {
    match serde_json::from_str::<Value>(raw) {
        Ok(mut args) => {
            mask_input_json(policy, &mut args);
            args.to_string()
        }
        Err(_) => mask_history_message(policy, "user", raw),
    }
}

fn mask_json(policy: &CompiledPolicy, value: &mut Value, key: &str) {
    match value {
        Value::String(text) => {
            if !is_reference(key, text) {
                *text = mask_history_message(policy, "user", text);
            }
        }
        Value::Number(number) => {
            let text = number.to_string();
            let masked = mask_history_message(policy, "user", &text);
            if masked != text {
                *value = Value::String(masked);
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| mask_json(policy, item, key)),
        Value::Object(fields) => fields
            .iter_mut()
            .for_each(|(name, field)| mask_json(policy, field, name)),
        Value::Null | Value::Bool(_) => {}
    }
}

/// An id or timestamp in a field that holds one: a digit rule must not break it. The shape alone is
/// not enough, because free text can have it too.
fn is_reference(key: &str, text: &str) -> bool {
    let id = key == "id"
        || ["Id", "Ids", "_id", "_ids"]
            .iter()
            .any(|end| key.ends_with(end));
    let time = key == "asOf" || key.ends_with("At") || key.ends_with("_at");
    (id && Uuid::parse_str(text).is_ok()) || (time && DateTime::parse_from_rfc3339(text).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agents_core::ai_policy::{AiPolicy, CustomRecognizer, PatternSpec, PiiAction, Validator};

    type TestResult<T = ()> = Result<T, String>;

    fn default_policy() -> TestResult<CompiledPolicy> {
        CompiledPolicy::compile(&AiPolicy::default().pii).map_err(|errors| format!("{errors:?}"))
    }

    #[test]
    fn json_masking_reads_numbers_and_spares_only_real_references() -> TestResult {
        let policy = default_policy()?;
        let id = "31710117-0845-4001-8000-317101170845";
        let mut value = serde_json::json!({
            "chatId": id,
            "createdAt": "2026-12-12T08:00:00Z",
            "count": 25,
            "nik": 3_171_011_708_450_001_u64,
            "items": [{"id": id, "text": "NIK 3171011708450001"}],
        });
        mask_input_json(&policy, &mut value);
        assert_eq!(
            value,
            serde_json::json!({
                "chatId": id,
                "createdAt": "2026-12-12T08:00:00Z",
                "count": 25,
                "nik": "[NIK]",
                "items": [{"id": id, "text": "NIK [NIK]"}],
            })
        );
        Ok(())
    }

    /// A rule that matches every run of digits, so any number left alone shows up.
    fn digit_policy() -> TestResult<CompiledPolicy> {
        let mut rules = AiPolicy::default().pii;
        rules.custom = vec![CustomRecognizer {
            name: "code".to_owned(),
            entity: "CODE".to_owned(),
            enabled: true,
            patterns: vec![PatternSpec {
                regex: r"\d{3,}".to_owned(),
                score: 1.0,
            }],
            context: Vec::new(),
            validator: Validator::None,
            deny_list: Vec::new(),
            input: PiiAction::Mask,
            output: PiiAction::Mask,
            min_score: 0.5,
        }];
        CompiledPolicy::compile(&rules).map_err(|errors| format!("{errors:?}"))
    }

    #[test]
    fn free_text_shaped_like_an_id_is_still_masked() -> TestResult {
        let policy = digit_policy()?;
        let id = "31710117-0845-4001-8000-317101170845";
        let mut value = serde_json::json!({"chatId": id, "query": id});
        mask_input_json(&policy, &mut value);
        assert_eq!(value.get("chatId"), Some(&serde_json::json!(id)));
        assert_ne!(value.get("query"), Some(&serde_json::json!(id)));
        Ok(())
    }

    #[test]
    fn a_table_query_still_runs_after_its_values_are_masked() -> TestResult {
        let policy = digit_policy()?;
        let mut query = serde_json::json!({
            "select": [{"column": "2024", "agg": "sum", "as": "total 7788"}],
            "filter": [{"column": "2024", "op": "in", "value": ["1234", 5678, {"column": "9012"}]}],
            "group_by": ["2024"],
            "order_by": [{"key": "total 7788", "dir": "desc"}, {"key": "2024", "dir": "asc"}],
            "include_derived": false,
            "limit": 100,
        });
        mask_table_query(&policy, &mut query);
        assert_eq!(
            query,
            serde_json::json!({
                "select": [{"column": "2024", "agg": "sum", "as": "total [CODE]"}],
                "filter": [
                    {"column": "2024", "op": "in", "value": ["[CODE]", "[CODE]", {"column": "[CODE]"}]}
                ],
                "group_by": ["2024"],
                "order_by": [{"key": "total [CODE]", "dir": "desc"}, {"key": "2024", "dir": "asc"}],
                "include_derived": false,
                "limit": 100,
            })
        );
        let mut odd = serde_json::json!({
            "filter": [{"column": "a", "op": "is 1234"}],
            "limit": 1234,
        });
        mask_table_query(&policy, &mut odd);
        assert_eq!(
            odd,
            serde_json::json!({"filter": [{"column": "a", "op": "is [CODE]"}], "limit": "[CODE]"})
        );
        Ok(())
    }

    #[test]
    fn call_arguments_are_masked_even_when_they_do_not_parse() -> TestResult {
        let policy = default_policy()?;
        assert_eq!(
            mask_call_arguments(&policy, r#"{"query":"NIK 3171011708450001"}"#),
            r#"{"query":"NIK [NIK]"}"#
        );
        assert_eq!(
            mask_call_arguments(&policy, r#"{"query":"NIK 3171011708450001"#),
            r#"{"query":"NIK [NIK]"#
        );
        Ok(())
    }
}
