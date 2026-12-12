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

/// The names in a table query: the table's own columns and fixed words. Masking one breaks the query
/// and hides nothing from the service that holds the table. An alias (`as`) is the model's own text.
const TABLE_QUERY_NAMES: [&str; 5] = ["column", "op", "agg", "group_by", "key"];

/// Applies the input rules to every text and number in a JSON value about to leave for a model or a
/// search provider.
pub(super) fn mask_input_json(policy: &CompiledPolicy, value: &mut Value) {
    mask_json(policy, value, "", &[]);
}

/// `mask_input_json` for a `kb_query_table` query: values are masked, column names are not.
fn mask_table_query(policy: &CompiledPolicy, query: &mut Value) {
    mask_json(policy, query, "", &TABLE_QUERY_NAMES);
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

fn mask_json(policy: &CompiledPolicy, value: &mut Value, key: &str, names: &[&str]) {
    match value {
        Value::String(text) => {
            if !names.contains(&key) && !is_reference(key, text) {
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
            .for_each(|item| mask_json(policy, item, key, names)),
        Value::Object(fields) => fields
            .iter_mut()
            .for_each(|(name, field)| mask_json(policy, field, name, names)),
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
    use agents_core::ai_policy::AiPolicy;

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
        assert!(is_reference("chatId", id));
        assert!(!is_reference("query", id));
        Ok(())
    }

    #[test]
    fn a_table_query_keeps_its_names_and_masks_its_values() -> TestResult {
        let policy = default_policy()?;
        let nik = "3171011708450001";
        let mut query = serde_json::json!({
            "select": [{"column": nik, "as": nik}],
            "filter": [{"column": nik, "op": "in", "value": [nik, 3_171_011_708_450_001_u64]}],
            "group_by": [nik],
        });
        mask_table_query(&policy, &mut query);
        assert_eq!(
            query,
            serde_json::json!({
                "select": [{"column": nik, "as": "[NIK]"}],
                "filter": [{"column": nik, "op": "in", "value": ["[NIK]", "[NIK]"]}],
                "group_by": [nik],
            })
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
