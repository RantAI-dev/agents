//! The names usage is reported under. `usage_events` keeps the provider's own model id, which a
//! customer never chose and cannot match to anything in the product.

use std::collections::BTreeMap;

use agents_llm::decision_model::DECISION_MODEL_FAMILY;

use crate::AppState;
use crate::routes_workspace::chat_replies::resolve_model_id;

/// `(requests, input tokens, output tokens, cost in micro-USD)`.
pub(super) type Tally = (i64, i64, i64, i64);

/// The house models beside the provider model each one runs on in this deployment.
pub(super) fn house_models(state: &AppState) -> [(&'static str, String); 3] {
    ["nano", "swift", "prime"].map(|name| (name, resolve_model_id(state, Some(name))))
}

/// What one usage row counts as. The purpose comes first: routing and safety run on whatever model
/// is configured for them, often the same one that answers chats. Any other model keeps its id.
fn usage_name<'a>(
    house: &'a [(&'static str, String)],
    model: &'a str,
    family: &str,
    purpose: &str,
) -> &'a str {
    if purpose == "decision" || family == DECISION_MODEL_FAMILY {
        return "decision";
    }
    if purpose == "guard" {
        return "safety";
    }
    house
        .iter()
        .find(|(_, id)| id == model)
        .map_or(model, |(name, _)| *name)
}

/// Folds `(model, family, purpose, tally)` rows into one per name, most requests first.
pub(super) fn by_name(
    house: &[(&'static str, String)],
    rows: &[(String, String, String, i64, i64, i64, i64)],
) -> Vec<(String, Tally)> {
    let mut named: BTreeMap<&str, Tally> = BTreeMap::new();
    for (model, family, purpose, requests, input, output, cost) in rows {
        let tally = named
            .entry(usage_name(house, model, family, purpose))
            .or_default();
        tally.0 += requests;
        tally.1 += input;
        tally.2 += output;
        tally.3 += cost;
    }
    let mut named: Vec<(String, Tally)> = named
        .into_iter()
        .map(|(name, tally)| (name.to_owned(), tally))
        .collect();
    named.sort_by_key(|(_, tally)| std::cmp::Reverse(tally.0));
    named
}

#[cfg(test)]
mod tests {
    use super::by_name;

    fn row(
        model: &str,
        family: &str,
        purpose: &str,
        requests: i64,
    ) -> (String, String, String, i64, i64, i64, i64) {
        (
            model.to_owned(),
            family.to_owned(),
            purpose.to_owned(),
            requests,
            10 * requests,
            requests,
            2 * requests,
        )
    }

    #[test]
    fn usage_is_named_by_purpose_then_by_house_model() {
        let house = [
            ("nano", "hy4-flash".to_owned()),
            ("swift", "deepseek".to_owned()),
            ("prime", "hy4".to_owned()),
        ];
        let rows = [
            row("hy4-flash", "tokenhub", "chat", 30),
            row("nano", "tokenhub", "chat", 1),
            row("hy4-flash", "tokenhub", "memory", 4),
            row("hy4-flash", "tokenhub", "decision", 7),
            row("~typesafe/jev-latest", "typesafe", "decision", 5),
            row("~typesafe/jev-latest", "typesafe", "eval", 3),
            row("Qwen/Qwen3Guard-Gen-4B", "openai-compatible", "guard", 6),
            row("hy4", "tokenhub", "chat", 2),
            row("kimi-k3.1-pro", "tokenhub", "chat", 1),
        ];
        let named = by_name(&house, &rows);
        let requests: Vec<(&str, i64)> = named
            .iter()
            .map(|(name, tally)| (name.as_str(), tally.0))
            .collect();
        assert_eq!(
            requests,
            [
                ("nano", 35),
                ("decision", 15),
                ("safety", 6),
                ("prime", 2),
                ("kimi-k3.1-pro", 1),
            ]
        );
        assert_eq!(named.first().map(|(_, t)| *t), Some((35, 350, 35, 70)));
    }
}
