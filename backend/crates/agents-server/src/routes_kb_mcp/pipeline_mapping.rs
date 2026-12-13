//! Typed evaluation of a pipeline step's `inputMapping` template.
//!
//! A mapping turns the run's input and the outputs of earlier steps into this step's arguments. It
//! is evaluated *before* dispatch, so nothing downstream (schema validation, consent sealing) ever
//! sees a placeholder.
//!
//! Supported placeholders:
//!
//! | Template                          | Result                                             |
//! |-----------------------------------|----------------------------------------------------|
//! | `"{{input}}"`                     | the run input, with its original JSON type         |
//! | `"{{prev}}"`                      | the previous step's output (the input for step 0)  |
//! | `"{{input.topic}}"`               | a dotted path, type preserved at the top level     |
//! | `"{{steps.0.id}}"`                | an earlier step's output path                      |
//! | `"{{steps.0.output.id}}"`         | documented alias for the same value                |
//! | `"Issue: {{prev.title}}"`         | string interpolation, non-strings rendered as JSON |
//!
//! A string that is exactly one placeholder yields the referenced value verbatim — a `number`
//! stays a number, an object stays an object — which is what the MCP schema validator needs. A
//! placeholder embedded in a larger string is rendered with `Display` semantics (`null` and an
//! unresolved path render as an empty string, objects and arrays as compact JSON).
//!
//! An unresolved path never fails the run: an exact placeholder becomes `null` and an interpolated
//! one becomes the empty string, so a missing field cannot leak a previous step's raw output.

use serde_json::{Map, Value};

/// Everything one step attempt's mapping can address.
pub(super) struct MappingContext<'a> {
    /// The run's initial input, exactly as the caller supplied it.
    pub input: Option<&'a Value>,
    /// The previous step's output; the run input for step 0.
    pub prev: Option<&'a Value>,
    /// Output of every step that has completed, indexed by step index.
    pub steps: &'a [Option<Value>],
}

/// Evaluates one mapping template, recursively, preserving JSON types.
pub(super) fn evaluate(mapping: &Value, context: &MappingContext<'_>) -> Value {
    match mapping {
        Value::String(text) => evaluate_string(text, context),
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| evaluate(item, context)).collect())
        }
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), evaluate(value, context)))
                .collect::<Map<String, Value>>(),
        ),
        other => other.clone(),
    }
}

fn evaluate_string(text: &str, context: &MappingContext<'_>) -> Value {
    if let Some(expression) = exact_placeholder(text) {
        return resolve(expression, context).unwrap_or(Value::Null);
    }
    Value::String(interpolate(text, context))
}

/// Returns the expression when `text` is exactly one placeholder, never a mixture.
fn exact_placeholder(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let inner = trimmed.strip_prefix("{{")?.strip_suffix("}}")?;
    if inner.contains("{{") || inner.contains("}}") {
        return None;
    }
    Some(inner.trim())
}

/// Replaces every `{{...}}` with its rendered value; an unclosed `{{` stays literal text.
fn interpolate(text: &str, context: &MappingContext<'_>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let Some(open) = rest.get(..start) else {
            break;
        };
        out.push_str(open);
        let after = rest.get(start + 2..).unwrap_or_default();
        let Some(end) = after.find("}}") else {
            // Unclosed placeholder: keep the remaining text verbatim.
            out.push_str(rest.get(start..).unwrap_or_default());
            return out;
        };
        let expression = after.get(..end).unwrap_or_default().trim();
        if let Some(value) = resolve(expression, context) {
            out.push_str(&render(&value));
        }
        rest = after.get(end + 2..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

/// Renders a resolved value inside a larger string.
fn render(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// Resolves `head.path.to.value` against the run's mapping context.
fn resolve(expression: &str, context: &MappingContext<'_>) -> Option<Value> {
    let mut segments = expression.split('.').map(str::trim);
    let head = segments.next()?;
    let path: Vec<&str> = segments.filter(|segment| !segment.is_empty()).collect();
    match head {
        "input" => walk(context.input?, &path),
        "prev" => walk(context.prev?, &path),
        "steps" => {
            let (index, tail) = path.split_first()?;
            let value = context.steps.get(index.parse::<usize>().ok()?)?.as_ref()?;
            walk(value, tail).or_else(|| {
                // `{{steps.0.output.id}}` is the documented alias for `{{steps.0.id}}`; the direct
                // path wins so an output that genuinely has an `output` field stays addressable.
                let (first, stripped) = tail.split_first()?;
                if *first == "output" {
                    walk(value, stripped)
                } else {
                    None
                }
            })
        }
        _ => None,
    }
}

/// Follows a dotted path through objects and arrays.
fn walk(value: &Value, path: &[&str]) -> Option<Value> {
    let mut current = value;
    for segment in path {
        current = match current {
            Value::Object(fields) => fields.get(*segment)?,
            Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current.clone())
}

/// Adds the steps that the mapping of step `step_index` takes something from.
pub(super) fn referenced_steps(mapping: &Value, step_index: usize, into: &mut Vec<usize>) {
    match mapping {
        Value::String(text) => {
            for rest in text.split("{{").skip(1) {
                let expression = rest.split("}}").next().unwrap_or_default();
                let mut segments = expression.split('.').map(str::trim);
                into.extend(match segments.next() {
                    Some("prev") => step_index.checked_sub(1),
                    Some("steps") => segments
                        .find(|segment| !segment.is_empty())
                        .and_then(|index| index.parse().ok()),
                    _ => None,
                });
            }
        }
        Value::Array(items) => {
            for item in items {
                referenced_steps(item, step_index, into);
            }
        }
        Value::Object(fields) => {
            for value in fields.values() {
                referenced_steps(value, step_index, into);
            }
        }
        _ => {}
    }
}

/// Statically validates one step's mapping before it is persisted.
///
/// Rejects an expression the evaluator would silently drop (an unknown root, an unclosed
/// placeholder) and a forward reference to a step that has not run yet, so a broken template fails
/// at authoring time instead of producing `null` arguments at run time.
pub(super) fn validate(mapping: &Value, step_index: usize) -> bool {
    match mapping {
        Value::String(text) => validate_string(text, step_index),
        Value::Array(items) => items.iter().all(|item| validate(item, step_index)),
        Value::Object(fields) => fields.values().all(|value| validate(value, step_index)),
        _ => true,
    }
}

fn validate_string(text: &str, step_index: usize) -> bool {
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = rest.get(start + 2..).unwrap_or_default();
        let Some(end) = after.find("}}") else {
            return false;
        };
        let expression = after.get(..end).unwrap_or_default().trim();
        if !valid_expression(expression, step_index) {
            return false;
        }
        rest = after.get(end + 2..).unwrap_or_default();
    }
    true
}

fn valid_expression(expression: &str, step_index: usize) -> bool {
    let mut segments = expression.split('.').map(str::trim);
    let Some(head) = segments.next() else {
        return false;
    };
    let path: Vec<&str> = segments.collect();
    if path.iter().any(|segment| segment.is_empty()) {
        return false;
    }
    match head {
        "input" | "prev" => true,
        "steps" => match path.first() {
            Some(index) => index
                .parse::<usize>()
                .is_ok_and(|reference| reference < step_index),
            None => false,
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn context<'a>(
        input: Option<&'a Value>,
        prev: Option<&'a Value>,
        steps: &'a [Option<Value>],
    ) -> MappingContext<'a> {
        MappingContext { input, prev, steps }
    }

    #[test]
    fn exact_placeholders_preserve_the_original_json_type() {
        let input = json!({ "topic": "ops", "limit": 3, "dry": true, "tags": ["a"] });
        let steps: Vec<Option<Value>> = Vec::new();
        let ctx = context(Some(&input), Some(&input), &steps);
        let mapping = json!({
            "whole": "{{input}}",
            "topic": "{{input.topic}}",
            "limit": "{{input.limit}}",
            "dry": "{{input.dry}}",
            "tags": "{{input.tags}}",
            "missing": "{{input.nope}}"
        });
        let evaluated = evaluate(&mapping, &ctx);
        assert_eq!(evaluated.get("whole"), Some(&input));
        assert_eq!(evaluated.get("topic"), Some(&json!("ops")));
        assert_eq!(evaluated.get("limit"), Some(&json!(3)));
        assert_eq!(evaluated.get("limit").and_then(Value::as_i64), Some(3));
        assert_eq!(evaluated.get("dry"), Some(&json!(true)));
        assert_eq!(evaluated.get("tags"), Some(&json!(["a"])));
        assert_eq!(evaluated.get("missing"), Some(&Value::Null));
    }

    #[test]
    fn step_paths_accept_the_documented_output_alias() {
        let input = json!("seed");
        let steps = vec![Some(json!({ "id": "abc", "output": { "id": "nested" } }))];
        let prev = steps.first().and_then(Option::as_ref);
        let ctx = context(Some(&input), prev, &steps);
        let mapping = json!({
            "direct": "{{steps.0.id}}",
            "aliased": "{{steps.0.output.id}}",
            "whole": "{{steps.0}}"
        });
        let evaluated = evaluate(&mapping, &ctx);
        assert_eq!(evaluated.get("direct"), Some(&json!("abc")));
        // The direct path wins, so a real `output` field stays addressable.
        assert_eq!(evaluated.get("aliased"), Some(&json!("nested")));
        assert_eq!(
            evaluated.get("whole"),
            Some(&json!({ "id": "abc", "output": { "id": "nested" } }))
        );
    }

    #[test]
    fn interpolation_renders_embedded_values_without_dropping_text() {
        let input = json!({ "title": "INC-42", "count": 2, "meta": { "a": 1 } });
        let steps: Vec<Option<Value>> = Vec::new();
        let ctx = context(Some(&input), Some(&input), &steps);
        let evaluated = evaluate(
            &json!({ "summary": "Issue {{prev.title}} x{{prev.count}} {{prev.meta}} {{prev.absent}}!" }),
            &ctx,
        );
        assert_eq!(
            evaluated.get("summary"),
            Some(&json!("Issue INC-42 x2 {\"a\":1} !"))
        );
    }

    #[test]
    fn arrays_and_nested_objects_are_evaluated_recursively() {
        let input = json!({ "q": "hello" });
        let steps: Vec<Option<Value>> = Vec::new();
        let ctx = context(Some(&input), None, &steps);
        let evaluated = evaluate(
            &json!({ "outer": [ { "inner": "{{input.q}}" }, "{{input.q}}", 7 ] }),
            &ctx,
        );
        assert_eq!(
            evaluated,
            json!({ "outer": [ { "inner": "hello" }, "hello", 7 ] })
        );
    }

    #[test]
    fn missing_previous_output_renders_empty_instead_of_leaking() {
        let steps: Vec<Option<Value>> = Vec::new();
        let ctx = context(None, None, &steps);
        assert_eq!(evaluate(&json!("{{prev}}"), &ctx), Value::Null);
        assert_eq!(
            evaluate(&json!("value: {{prev.secret}}"), &ctx),
            json!("value: ")
        );
    }

    #[test]
    fn validation_rejects_unknown_roots_forward_references_and_unclosed_braces() {
        assert!(validate(&json!({ "q": "{{input.topic}}" }), 0));
        assert!(validate(&json!({ "q": "{{prev.id}}" }), 0));
        assert!(validate(&json!({ "q": "{{steps.1.x}}" }), 2));
        assert!(!validate(&json!({ "q": "{{steps.2.x}}" }), 2));
        assert!(!validate(&json!({ "q": "{{steps}}" }), 2));
        assert!(!validate(&json!({ "q": "{{unknown.x}}" }), 2));
        assert!(!validate(&json!({ "q": "{{input.x" }), 2));
        assert!(!validate(&json!({ "q": "{{input..x}}" }), 2));
        assert!(validate(&json!({ "q": 4, "n": null, "list": [1, 2] }), 0));
    }
}
