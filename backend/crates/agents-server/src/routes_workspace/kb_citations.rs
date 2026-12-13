//! The numbers of a turn's sources.
//!
//! The model cites a source by the number in the tool result, and the reader looks that number up in
//! the list saved with the answer. Both come from here, before the result is written out, so a
//! source the turn already has keeps the number it was first given.

use std::collections::BTreeMap;

use serde_json::Value;

use super::citation_access::as_citation;
use super::common::ChatCitationDto;

/// The sources of one tool result.
pub(super) struct Numbered {
    /// Every source once, as the model is to see it.
    pub shown: Vec<ChatCitationDto>,
    /// The ones the turn did not have yet, to append to its list.
    pub new: Vec<ChatCitationDto>,
}

/// Whether two citations point at the same text in the same place.
pub(crate) fn is_same(a: &ChatCitationDto, b: &ChatCitationDto) -> bool {
    a.doc_id == b.doc_id && a.page == b.page && a.snippet == b.snippet
}

/// Numbers `hits` against `known`, the turn's list so far.
pub(super) fn number_citations(known: &[ChatCitationDto], hits: Vec<ChatCitationDto>) -> Numbered {
    let mut last = known.iter().map(|cite| cite.index).max().unwrap_or(0);
    let mut numbered = Numbered {
        shown: Vec::with_capacity(hits.len()),
        new: Vec::new(),
    };
    for mut hit in hits {
        if numbered.shown.iter().any(|seen| is_same(seen, &hit)) {
            continue;
        }
        if let Some(cite) = known.iter().find(|cite| is_same(cite, &hit)) {
            // The receipt goes with the number; the score is this search's own.
            hit.index = cite.index;
            hit.evidence_id = cite.evidence_id;
        } else {
            last = last.saturating_add(1);
            hit.index = last;
            numbered.new.push(hit.clone());
        }
        numbered.shown.push(hit);
    }
    numbered
}

// ---------------------------------------------------------------------------
// Pipelines
// ---------------------------------------------------------------------------

/// What a number in a step's text stands for. `None` when two of its searches use it differently.
type Renumbering = BTreeMap<u32, Option<u32>>;

/// Gives the sources in a pipeline's result the turn's numbers, also where its texts cite them. Each
/// search of a pipeline counts from one, so its numbers mean nothing next to those of the turn.
///
/// `cites` holds, for each step, the steps whose sources its text can cite. Returns the sources that
/// are new to the turn.
pub(super) fn number_pipeline(
    known: &[ChatCitationDto],
    payload: &mut Value,
    cites: &[Vec<usize>],
) -> Vec<ChatCitationDto> {
    let Some(steps) = payload.get_mut("stepStates").and_then(Value::as_array_mut) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for step in steps.iter_mut() {
        drop_withheld(step);
        collect(step, &mut found);
    }
    let Numbered { shown, new } = number_citations(known, found);
    let own: Vec<BTreeMap<u32, u32>> = steps
        .iter_mut()
        .map(|step| {
            let mut numbers = BTreeMap::new();
            renumber(step, &shown, &mut numbers);
            numbers
        })
        .collect();
    for (index, step) in steps.iter_mut().enumerate() {
        let mut numbers = Renumbering::new();
        for source in cites.get(index).into_iter().flatten() {
            for (from, to) in own.get(*source).into_iter().flatten() {
                numbers
                    .entry(*from)
                    .and_modify(|known| *known = known.filter(|known| known == to))
                    .or_insert(Some(*to));
            }
        }
        if !numbers.is_empty()
            && let Some(output) = step.get_mut("output")
        {
            rewrite(output, &numbers);
        }
    }
    new
}

/// A withheld source has nothing left to cite, and its number would be read as one of the turn's.
fn drop_withheld(value: &mut Value) {
    match value {
        Value::Array(items) => {
            items.retain(|item| as_citation(item).is_none_or(|cite| cite.available));
            items.iter_mut().for_each(drop_withheld);
        }
        Value::Object(fields) => fields.values_mut().for_each(drop_withheld),
        _ => {}
    }
}

fn collect(value: &Value, found: &mut Vec<ChatCitationDto>) {
    if let Some(cite) = as_citation(value) {
        found.push(cite);
        return;
    }
    match value {
        Value::Array(items) => items.iter().for_each(|item| collect(item, found)),
        Value::Object(fields) => fields.values().for_each(|item| collect(item, found)),
        _ => {}
    }
}

fn renumber(value: &mut Value, shown: &[ChatCitationDto], numbers: &mut BTreeMap<u32, u32>) {
    if let Some(mut cite) = as_citation(value) {
        if let Some(numbered) = shown.iter().find(|seen| is_same(seen, &cite)) {
            numbers.insert(cite.index, numbered.index);
            cite.index = numbered.index;
            cite.evidence_id = numbered.evidence_id;
            *value = serde_json::to_value(cite).unwrap_or(Value::Null);
        }
        return;
    }
    match value {
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| renumber(item, shown, numbers)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|item| renumber(item, shown, numbers)),
        _ => {}
    }
}

/// Rewrites the numbers in the texts of a step's output. A passage holds what a document says, and a
/// number in there is the document's own.
fn rewrite(value: &mut Value, numbers: &Renumbering) {
    if as_citation(value).is_some() {
        return;
    }
    match value {
        Value::String(text) => *text = rewrite_text(text, numbers),
        Value::Array(items) => items.iter_mut().for_each(|item| rewrite(item, numbers)),
        Value::Object(fields) => {
            // A search repeats its first passage as `summary`, next to its hits.
            let passages: Vec<String> = fields
                .get("hits")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(as_citation)
                .map(|cite| cite.snippet)
                .collect();
            fields
                .values_mut()
                .filter(|item| {
                    !item
                        .as_str()
                        .is_some_and(|text| passages.iter().any(|p| p == text))
                })
                .for_each(|item| rewrite(item, numbers));
        }
        _ => {}
    }
}

/// `[1]` and `[1, 2]` with the turn's numbers. A number that stands for no source of the pipeline is
/// left out next to one that does, and so is one that could stand for two: a missing number is
/// better than a wrong source.
fn rewrite_text(text: &str, numbers: &Renumbering) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('[') {
        out.push_str(before);
        rest = after;
        // A list in JSON is data.
        let is_data = out.ends_with([':', '=', ',', '{', '[']);
        let marker = after.split_once(']').filter(|_| !is_data);
        let cited: Option<Vec<u32>> = marker.and_then(|(inside, _)| {
            inside
                .split(',')
                .map(|number| number.trim().parse().ok())
                .collect()
        });
        let (Some((_, after)), Some(cited)) = (marker, cited) else {
            out.push('[');
            continue;
        };
        if !cited.iter().any(|number| numbers.contains_key(number)) {
            out.push('[');
            continue;
        }
        let mut kept: Vec<String> = Vec::with_capacity(cited.len());
        for number in cited {
            let number = numbers.get(&number).copied().flatten();
            kept.extend(number.map(|number| number.to_string()));
        }
        kept.dedup();
        if kept.is_empty() {
            out.truncate(out.trim_end().len());
        } else {
            out.push('[');
            out.push_str(&kept.join(", "));
            out.push(']');
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    fn hit(snippet: &str, page: i32) -> ChatCitationDto {
        ChatCitationDto {
            index: 1,
            doc_id: Uuid::nil(),
            kb_id: Uuid::nil(),
            title: "Doc".to_owned(),
            filename: "doc.md".to_owned(),
            snippet: snippet.to_owned(),
            page,
            score: 1.0,
            evidence_id: Some(Uuid::now_v7()),
            available: true,
        }
    }

    fn indices(cites: &[ChatCitationDto]) -> Vec<u32> {
        cites.iter().map(|cite| cite.index).collect()
    }

    #[test]
    fn a_source_keeps_its_first_number_across_searches_and_inside_one() {
        let mut turn = number_citations(&[], vec![hit("a", 1), hit("b", 1)]).new;
        assert_eq!(indices(&turn), [1, 2]);

        let again = vec![hit("c", 1), hit("b", 1), hit("c", 1), hit("b", 2)];
        let second = number_citations(&turn, again);
        assert_eq!(indices(&second.shown), [3, 2, 4]);
        assert_eq!(indices(&second.new), [3, 4]);
        let receipt = |cites: &[ChatCitationDto], index| {
            let found = cites.iter().find(|cite| cite.index == index);
            found.and_then(|cite| cite.evidence_id)
        };
        assert_eq!(receipt(&second.shown, 2), receipt(&turn, 2));
        assert_ne!(receipt(&second.shown, 3), None);

        turn.extend(second.new);
        let third = number_citations(&turn, vec![hit("d", 1), hit("c", 1)]);
        assert_eq!(indices(&third.shown), [5, 3]);
    }

    #[test]
    fn the_numbers_in_a_text_follow_their_sources() {
        let numbers = Renumbering::from([(1, Some(4)), (2, Some(1)), (3, None)]);
        for (text, expected) in [
            ("A [1]. B[2], C [1][2].", "A [4]. B[1], C [4][1]."),
            ("Both [1, 2].", "Both [4, 1]."),
            // A number without a source, alone and next to one that has one.
            ("In [2024] and [1, 9].", "In [2024] and [4]."),
            ("Either [3], or [3, 1].", "Either, or [4]."),
            (
                "Data {\"ids\":[1],\"more\":[[1],[2]]} stays.",
                "Data {\"ids\":[1],\"more\":[[1],[2]]} stays.",
            ),
            (
                "Open [1 and [x] and [] é [1]",
                "Open [1 and [x] and [] é [4]",
            ),
            ("", ""),
        ] {
            assert_eq!(rewrite_text(text, &numbers), expected, "{text}");
        }
    }

    #[test]
    fn a_text_that_could_mean_two_sources_names_neither() {
        let found =
            |snippet: &str| json!({ "output": { "hits": [hit(snippet, 1)], "summary": "s [1]" } });
        let mut payload = json!({ "stepStates": [
            found("a"), found("b"), { "output": "One [1]." }, { "output": "First [1]." }
        ] });
        let known = number_citations(&[], vec![hit("z", 1)]).new;
        let cites = [vec![], vec![], vec![0, 1], vec![0]];
        let new = number_pipeline(&known, &mut payload, &cites);
        assert_eq!(indices(&new), [2, 3]);
        let text = |step: usize| payload.pointer(&format!("/stepStates/{step}/output"));
        assert_eq!(text(2), Some(&json!("One.")));
        assert_eq!(text(3), Some(&json!("First [2].")));
        let second = payload.pointer("/stepStates/1/output");
        assert_eq!(
            second.and_then(|o| o.pointer("/hits/0/index")),
            Some(&json!(3))
        );
        assert_eq!(second.and_then(|o| o.get("summary")), Some(&json!("s [1]")));
    }

    #[test]
    fn a_text_next_to_passages_is_renumbered_and_the_passages_are_not() {
        let mut payload = json!({ "stepStates": [
            { "output": { "query": "q", "hits": [hit("a [1]", 1)], "summary": "a [1]" } },
            { "output": {
                "hits": [hit("a [1]", 1)], "summary": "a [1]", "answer": "So [1].",
                "more": { "note": "And [1].", "hits": ["Says [1]."] }
            } }
        ] });
        let known = number_citations(&[], vec![hit("z", 1)]).new;
        let new = number_pipeline(&known, &mut payload, &[vec![], vec![0]]);
        assert_eq!(indices(&new), [2]);
        let output = payload.pointer("/stepStates/1/output");
        for (pointer, expected) in [
            ("/hits/0/index", json!(2)),
            ("/hits/0/snippet", json!("a [1]")),
            // The search gives its best passage as a summary too.
            ("/summary", json!("a [1]")),
            ("/answer", json!("So [2].")),
            ("/more/note", json!("And [2].")),
            ("/more/hits/0", json!("Says [2].")),
        ] {
            let found = output.and_then(|output| output.pointer(pointer));
            assert_eq!(found, Some(&expected), "{pointer}");
        }
    }

    #[test]
    fn a_withheld_source_gets_no_number() {
        let mut gone = hit("", 1);
        gone.available = false;
        let mut payload = json!({ "stepStates": [{ "output": { "hits": [gone, hit("b", 1)] } }] });
        let new = number_pipeline(&[], &mut payload, &[vec![]]);
        assert_eq!(indices(&new), [1]);
        let hits = payload.pointer("/stepStates/0/output/hits");
        assert_eq!(hits.and_then(Value::as_array).map(Vec::len), Some(1));
    }
}
