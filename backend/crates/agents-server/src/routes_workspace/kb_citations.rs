//! The numbers of a turn's sources.
//!
//! The model cites a source by the number in the tool result, and the reader looks that number up in
//! the list saved with the answer. Both come from here, before the result is written out, so a
//! source the turn already has keeps the number it was first given.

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

#[cfg(test)]
mod tests {
    use super::*;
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
}
