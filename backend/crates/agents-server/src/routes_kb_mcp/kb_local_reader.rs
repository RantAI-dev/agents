//! The outline and the text of a document that is stored here, for the REST routes and the model's
//! reading tools alike.
//!
//! Every place in a document is a byte range of its stored text. The outline, the pages and a
//! continuation cursor all speak of the same ranges, so what one names the other finds.

use std::ops::Range;

use agents_kb::{
    ContentSelector, RemoteContentRange, RemoteContentResponse, RemoteSectionDto,
    RemoteStructureResponse,
};
use agents_kernel::{ApiError, FieldError};
use uuid::Uuid;

use super::dto::KbContentQuery;
use super::kb::MAX_DOC_PAGES;
use super::kb_evidence::sha256_hex;
use crate::routes_workspace::file_extract::marked_page;

const DEFAULT_READ_CHARS: u32 = 12_000;
pub(crate) const MIN_READ_CHARS: u32 = 500;
const MAX_READ_CHARS: u32 = 50_000;

/// A document as it is stored here.
pub(crate) struct LocalDocument<'a> {
    pub id: Uuid,
    pub content: &'a str,
    pub page_count: i32,
}

/// Why a place in a document cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalReadError {
    UnknownSection,
    InvalidCursor,
    PageOutOfRange,
    ChunkOutOfRange,
}

impl LocalReadError {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::UnknownSection => "unknown_section",
            Self::InvalidCursor => "invalid_cursor",
            Self::PageOutOfRange => "page_out_of_range",
            Self::ChunkOutOfRange => "chunk_out_of_range",
        }
    }

    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::UnknownSection => {
                "This document has no such section. Use a section id from its outline."
            }
            Self::InvalidCursor => {
                "This cursor does not belong to this version of the document. Start reading again without it."
            }
            Self::PageOutOfRange => "This document has no such pages.",
            Self::ChunkOutOfRange => "This document has no such chunks.",
        }
    }

    const fn parameter(self) -> &'static str {
        match self {
            Self::UnknownSection => "section",
            Self::InvalidCursor => "cursor",
            Self::PageOutOfRange => "pageStart",
            Self::ChunkOutOfRange => "chunkStart",
        }
    }
}

impl From<LocalReadError> for ApiError {
    fn from(error: LocalReadError) -> Self {
        Self::invalid(vec![FieldError::new(
            error.parameter(),
            error.code(),
            error.message(),
        )])
    }
}

impl KbContentQuery {
    /// What to read. A range with one end given is the single page or chunk at a start, and
    /// everything up to an end.
    pub(crate) fn selector(&self) -> ContentSelector {
        let filled = |value: &Option<String>| value.clone().filter(|s| !s.trim().is_empty());
        let range = |start: Option<i32>, end: Option<i32>, first: i32| match (start, end) {
            (Some(start), end) => Some((start, end.unwrap_or(start))),
            (None, Some(end)) => Some((first, end)),
            (None, None) => None,
        };
        if let Some(cursor) = filled(&self.cursor) {
            ContentSelector::Cursor(cursor)
        } else if let Some(section) = filled(&self.section) {
            ContentSelector::Section(section)
        } else if let Some((start, end)) = range(self.page_start, self.page_end, 1) {
            ContentSelector::PageRange { start, end }
        } else if let Some((start, end)) = range(self.chunk_start, self.chunk_end, 0) {
            ContentSelector::ChunkRange { start, end }
        } else {
            ContentSelector::Whole
        }
    }
}

// ---------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------

/// Where each page of a PDF is, from the lines its extraction put above them. `None` for any other
/// text. A page that had nothing to read has no such line and is empty.
///
/// Extraction starts with one, and its numbers only go up, as far as the document has pages. Every
/// other line that looks like one was typed by somebody and is text like the rest.
fn marked_spans(content: &str, count: usize) -> Option<Vec<Range<usize>>> {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut position = 0;
    for line in content.split_inclusive('\n') {
        let last = starts.last().map_or(0, |(page, _)| *page);
        if let Some(page) = marked_page(line).filter(|page| (last + 1..=count).contains(page)) {
            starts.push((page, position));
        } else if position == 0 {
            return None;
        }
        position += line.len();
    }
    let mut spans = Vec::with_capacity(count);
    let mut starts = starts.into_iter().peekable();
    for page in 1..=count {
        let own = starts.next_if(|(marked, _)| *marked == page);
        let next = starts.peek().map_or(content.len(), |(_, start)| *start);
        // Text before the first marker cannot be: the text starts with it.
        spans.push(match own {
            Some((_, start)) => start..next,
            None if spans.is_empty() => 0..0,
            None => next..next,
        });
    }
    Some(spans)
}

/// The page of a PDF that holds a character, counted in the text with one space between its words.
/// `None` for any other text.
pub(super) fn marked_page_at(content: &str, page_count: i32, character: usize) -> Option<i32> {
    let count = usize::try_from(page_count.clamp(1, MAX_DOC_PAGES)).unwrap_or(1);
    let mut end = 0;
    let mut found = None;
    for (index, span) in marked_spans(content, count)?.into_iter().enumerate() {
        let text = content.get(span).unwrap_or_default();
        let length: usize = text
            .split_whitespace()
            .map(|word| word.chars().count() + 1)
            .sum();
        if length > 0 && character >= end {
            found = Some(number(index).saturating_add(1));
        }
        end += length;
    }
    found
}

/// Where each page is. The pages of a PDF are its own; those of any other text are an estimate.
/// Paragraphs are then kept whole and packed towards `page_count` pages of roughly
/// the same length; a short text leaves the last pages empty, and a blank one is a single page.
fn page_spans(content: &str, page_count: i32) -> Vec<Range<usize>> {
    let count = usize::try_from(page_count.clamp(1, MAX_DOC_PAGES)).unwrap_or(1);
    if let Some(marked) = marked_spans(content, count) {
        return marked;
    }
    let mut paragraphs: Vec<(Range<usize>, usize)> = Vec::new();
    let mut position = 0;
    for part in content.split("\n\n") {
        let text = part.trim();
        if !text.is_empty() {
            let start = position + (part.len() - part.trim_start().len());
            paragraphs.push((start..start + text.len(), text.chars().count()));
        }
        position += part.len() + 2;
    }
    if paragraphs.is_empty() {
        return std::iter::once(0..content.len()).collect();
    }
    let total: usize = paragraphs.iter().map(|(_, chars)| chars).sum();
    let budget = total.div_ceil(count);
    let mut pages: Vec<Range<usize>> = Vec::with_capacity(count);
    let mut current: Option<(Range<usize>, usize)> = None;
    for (span, chars) in paragraphs {
        current = match current {
            Some((page, length)) if length + chars > budget && pages.len() + 1 < count => {
                pages.push(page);
                Some((span, chars))
            }
            // The blank line between two paragraphs counts for two.
            Some((page, length)) => Some((page.start..span.end, length + 2 + chars)),
            None => Some((span, chars)),
        };
    }
    pages.extend(current.map(|(page, _)| page));
    pages.resize(count, content.len()..content.len());
    pages
}

/// The text of every page, with one blank line between paragraphs.
pub(super) fn split_pages(content: &str, page_count: i32) -> Vec<String> {
    if content.trim().is_empty() {
        return vec![content.to_owned()];
    }
    page_spans(content, page_count)
        .into_iter()
        .map(|span| {
            content
                .get(span)
                .unwrap_or_default()
                .split("\n\n")
                .map(str::trim)
                .filter(|paragraph| !paragraph.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n")
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

struct Section {
    title: String,
    level: i32,
    span: Range<usize>,
}

/// Every heading starts a section that ends at the next one. Text before the first heading is a
/// section named after the document, and so is a document without headings.
fn sections(title: &str, content: &str) -> Vec<Section> {
    let mut found: Vec<Section> = Vec::new();
    let mut position = 0;
    for line in content.split_inclusive('\n') {
        let start = position;
        position += line.len();
        let trimmed = line.trim();
        let heading = trimmed.trim_start_matches('#');
        let marks = trimmed.len() - heading.len();
        if marks == 0 || heading.trim().is_empty() {
            continue;
        }
        if let Some(previous) = found.last_mut() {
            previous.span.end = start;
        } else if content.get(..start).is_some_and(|s| !s.trim().is_empty()) {
            found.push(Section {
                title: title.to_owned(),
                level: 1,
                span: 0..start,
            });
        }
        found.push(Section {
            title: heading.trim().to_owned(),
            level: i32::try_from(marks).unwrap_or(6).min(6),
            span: start..content.len(),
        });
    }
    if found.is_empty() {
        found.push(Section {
            title: title.to_owned(),
            level: 1,
            span: 0..content.len(),
        });
    }
    found
}

fn section_id(index: usize) -> String {
    format!("sec-{}", index.saturating_add(1))
}

/// The last span that starts at or before `offset`. An empty page holds nothing.
fn index_at<'a>(spans: impl Iterator<Item = &'a Range<usize>>, offset: usize) -> usize {
    spans
        .enumerate()
        .take_while(|(_, span)| span.start <= offset)
        .filter(|(_, span)| !span.is_empty())
        .last()
        .map_or(0, |(index, _)| index)
}

fn number(index: usize) -> i32 {
    i32::try_from(index).unwrap_or(i32::MAX)
}

/// The pages and chunks the text in `span` comes from. White space at its ends belongs to neither.
fn located(span: Range<usize>, content: &str, page_count: i32) -> RemoteContentRange {
    let text = content.get(span.clone()).unwrap_or_default();
    let first = span.start + (text.len() - text.trim_start().len());
    let last = (span.start + text.trim_end().len())
        .saturating_sub(1)
        .max(first);
    let pages = page_spans(content, page_count);
    let chunks = sections("", content);
    let page = |offset| number(index_at(pages.iter(), offset)).saturating_add(1);
    let chunk = |offset| number(index_at(chunks.iter().map(|s| &s.span), offset));
    RemoteContentRange {
        chunk_start: chunk(first),
        chunk_end: chunk(last),
        page_start: Some(page(first)),
        page_end: Some(page(last)),
    }
}

/// The outline of a document that is stored here. A section is also its one chunk.
pub(crate) fn build_local_structure(
    document: &LocalDocument<'_>,
    title: &str,
) -> RemoteStructureResponse {
    let content = document.content;
    let pages = page_spans(content, document.page_count);
    let page = |offset| number(index_at(pages.iter(), offset)).saturating_add(1);
    let sections = sections(title, content)
        .into_iter()
        .enumerate()
        .map(|(index, section)| {
            let text = content.get(section.span.clone()).unwrap_or_default();
            let last = (section.span.start + text.trim_end().len()).saturating_sub(1);
            RemoteSectionDto {
                id: section_id(index),
                path: vec![section.title.clone()],
                title: section.title,
                level: section.level,
                page_start: Some(page(section.span.start)),
                page_end: Some(page(last.max(section.span.start))),
                chunk_start: number(index),
                chunk_end: number(index),
                estimated_chars: i64::try_from(text.chars().count()).unwrap_or(i64::MAX),
                marker: None,
            }
        })
        .collect();
    RemoteStructureResponse {
        document_id: document.id.to_string(),
        title: title.to_owned(),
        outline_version: Some(2),
        sections,
        figures: Vec::new(),
        pages: Vec::new(),
        estimated_chars: Some(i64::try_from(content.chars().count()).unwrap_or(i64::MAX)),
        truncated: false,
    }
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// Ties a cursor to one document and one state of its text: an offset means nothing in another.
fn fingerprint(document: &LocalDocument<'_>) -> String {
    let mut digest = sha256_hex(format!("{}\n{}", document.id, document.content).as_bytes());
    digest.truncate(16);
    digest
}

fn cursor_for(document: &LocalDocument<'_>, rest: &Range<usize>) -> String {
    format!("{}.{}.{}", rest.start, rest.end, fingerprint(document))
}

fn cursor_span(document: &LocalDocument<'_>, cursor: &str) -> Option<Range<usize>> {
    let mut parts = cursor.trim().splitn(3, '.');
    let start: usize = parts.next()?.parse().ok()?;
    let end: usize = parts.next()?.parse().ok()?;
    if parts.next()? != fingerprint(document) || start >= end {
        return None;
    }
    // `get` also refuses an offset inside a character.
    document.content.get(start..end).map(|_| start..end)
}

fn selected(
    document: &LocalDocument<'_>,
    selector: &ContentSelector,
) -> Result<Range<usize>, LocalReadError> {
    let content = document.content;
    match selector {
        ContentSelector::Whole => Ok(0..content.len()),
        ContentSelector::Cursor(cursor) => {
            cursor_span(document, cursor).ok_or(LocalReadError::InvalidCursor)
        }
        ContentSelector::Section(id) => sections("", content)
            .into_iter()
            .enumerate()
            .find(|(index, _)| section_id(*index) == id.trim())
            .map(|(_, section)| section.span)
            .ok_or(LocalReadError::UnknownSection),
        ContentSelector::PageRange { start, end } => {
            let last = document.page_count.clamp(1, MAX_DOC_PAGES);
            if *start < 1 || end < start || *start > last {
                return Err(LocalReadError::PageOutOfRange);
            }
            let pages = page_spans(content, document.page_count);
            let page = |number: i32| {
                let index = usize::try_from(number - 1).unwrap_or(usize::MAX);
                pages
                    .get(index)
                    .cloned()
                    .unwrap_or(content.len()..content.len())
            };
            Ok(page(*start).start..page((*end).min(last)).end)
        }
        ContentSelector::ChunkRange { start, end } => {
            let chunks = sections("", content);
            let first = usize::try_from(*start)
                .ok()
                .filter(|_| end >= start)
                .and_then(|index| chunks.get(index))
                .ok_or(LocalReadError::ChunkOutOfRange)?;
            let last = usize::try_from(*end)
                .ok()
                .and_then(|index| chunks.get(index))
                .map_or(content.len(), |chunk| chunk.span.end);
            Ok(first.span.start..last)
        }
    }
}

/// Reads the selected part, up to `max_chars`. What is left out is reached with `next_cursor`, which
/// continues exactly where the text stopped and ends where the selection ends.
pub(crate) fn read_local(
    document: &LocalDocument<'_>,
    selector: &ContentSelector,
    max_chars: Option<u32>,
) -> Result<RemoteContentResponse, LocalReadError> {
    let limit = max_chars
        .unwrap_or(DEFAULT_READ_CHARS)
        .clamp(MIN_READ_CHARS, MAX_READ_CHARS);
    let span = selected(document, selector)?;
    let all = document.content.get(span.clone()).unwrap_or_default();
    let text = usize::try_from(limit)
        .ok()
        .and_then(|limit| all.char_indices().nth(limit))
        .and_then(|(cut, _)| all.get(..cut))
        .unwrap_or(all);
    let rest = span.start + text.len()..span.end;
    let mut range = located(
        span.start..rest.start,
        document.content,
        document.page_count,
    );
    if let ContentSelector::PageRange { start, .. } = selector
        && text.trim().is_empty()
    {
        (range.page_start, range.page_end) = (Some(*start), Some(*start));
    }
    Ok(RemoteContentResponse {
        document_id: document.id.to_string(),
        text: text.to_owned(),
        range: Some(range),
        truncated: !rest.is_empty(),
        next_cursor: (!rest.is_empty()).then(|| cursor_for(document, &rest)),
        refs: Vec::new(),
        degrades: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(content: &str, page_count: i32) -> LocalDocument<'_> {
        LocalDocument {
            id: Uuid::nil(),
            content,
            page_count,
        }
    }

    fn read(
        content: &str,
        pages: i32,
        selector: &ContentSelector,
    ) -> Result<RemoteContentResponse, LocalReadError> {
        read_local(&document(content, pages), selector, None)
    }

    fn pages_of(response: &RemoteContentResponse) -> Option<(i32, i32)> {
        let range = response.range.as_ref()?;
        Some((range.page_start?, range.page_end?))
    }

    const MANUAL: &str = "Intro line.\n\n# Alpha\n\nAlpha text.\n\n## Beta\n\nBeta text.\n";

    #[test]
    fn every_section_of_the_outline_reads_as_its_own_text() -> Result<(), LocalReadError> {
        let outline = build_local_structure(&document(MANUAL, 1), "Manual");
        let titles: Vec<&str> = outline.sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Manual", "Alpha", "Beta"]);
        let mut joined = String::new();
        for (section, has) in outline.sections.iter().zip(["Intro", "Alpha t", "Beta t"]) {
            let by_id = read(MANUAL, 1, &ContentSelector::Section(section.id.clone()))?;
            assert!(by_id.text.contains(has), "{}: {}", section.id, by_id.text);
            let (start, end) = (section.chunk_start, section.chunk_end);
            let by_chunk = read(MANUAL, 1, &ContentSelector::ChunkRange { start, end })?;
            assert_eq!(by_chunk.text, by_id.text);
            let range = by_id.range.as_ref();
            assert_eq!(
                range.map(|r| (r.chunk_start, r.chunk_end)),
                Some((start, end))
            );
            joined.push_str(&by_id.text);
        }
        assert_eq!(joined, MANUAL);
        Ok(())
    }

    #[test]
    fn a_heading_right_under_the_title_is_not_lost() {
        let outline = build_local_structure(&document("# Title\n## Part\ntext", 1), "t");
        let titles: Vec<&str> = outline.sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Title", "Part"]);
    }

    #[test]
    fn what_does_not_exist_is_an_error_and_never_the_start() {
        let pages = |start, end| ContentSelector::PageRange { start, end };
        let chunks = |start, end| ContentSelector::ChunkRange { start, end };
        for (selector, error) in [
            (
                ContentSelector::Section("sec-9".to_owned()),
                LocalReadError::UnknownSection,
            ),
            (pages(0, 1), LocalReadError::PageOutOfRange),
            (pages(3, 3), LocalReadError::PageOutOfRange),
            (pages(2, 1), LocalReadError::PageOutOfRange),
            (chunks(-1, 0), LocalReadError::ChunkOutOfRange),
            (chunks(3, 3), LocalReadError::ChunkOutOfRange),
            (chunks(1, 0), LocalReadError::ChunkOutOfRange),
        ] {
            assert_eq!(
                read(MANUAL, 2, &selector).err(),
                Some(error),
                "{selector:?}"
            );
        }
        assert!(read(MANUAL, 2, &pages(2, 9)).is_ok());
        assert!(read(MANUAL, 2, &chunks(2, 9)).is_ok());
    }

    #[test]
    fn a_page_is_the_text_a_receipt_shows_for_it() -> Result<(), LocalReadError> {
        let content = "One one.\n\nTwo two.\n\n\n  Three three.\n\nFour four.";
        let shown = split_pages(content, 3);
        assert_eq!(shown.len(), 3);
        for (number, page) in (1..).zip(&shown) {
            let (start, end) = (number, number);
            let read = read(content, 3, &ContentSelector::PageRange { start, end })?;
            let words = |text: &str| {
                text.split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            };
            assert_eq!(words(&read.text), words(page), "page {number}");
            assert_eq!(pages_of(&read), Some((number, number)));
        }
        Ok(())
    }

    #[test]
    fn pages_past_the_text_are_empty() -> Result<(), LocalReadError> {
        assert_eq!(split_pages("Only.", 3), ["Only.", "", ""]);
        assert_eq!(split_pages("  ", 3), ["  "]);
        let last = read("Only.", 3, &ContentSelector::PageRange { start: 3, end: 3 })?;
        assert_eq!((last.text.as_str(), pages_of(&last)), ("", Some((3, 3))));
        assert!(!last.truncated);
        let blank = read("", 1, &ContentSelector::Whole)?;
        assert_eq!((blank.text.as_str(), blank.truncated), ("", false));
        Ok(())
    }

    fn page_texts(content: &str, pages: i32) -> Result<Vec<String>, LocalReadError> {
        (1..=pages)
            .map(|page| {
                let (start, end) = (page, page);
                let part = read(content, pages, &ContentSelector::PageRange { start, end })?;
                assert_eq!(pages_of(&part), Some((page, page)), "{content:?}");
                Ok(part.text.trim().to_owned())
            })
            .collect()
    }

    #[test]
    fn a_pdf_is_read_by_the_pages_it_has() -> Result<(), LocalReadError> {
        let two = "--- Page 1 ---\nShort.\n--- Page 2 ---\nA second page.\n\nWith more on it.\n";
        let pages = page_texts(two, 2)?;
        assert_eq!(
            pages,
            [
                "--- Page 1 ---\nShort.",
                two.get(22..).unwrap_or_default().trim()
            ]
        );
        assert_eq!(split_pages(two, 2).len(), 2);
        assert!(split_pages(two, 2).iter().all(|page| !page.is_empty()));
        // A page without any text has no marker; one that was drawn has another.
        let gaps = "--- Page 2 (visual/scanned) ---\nStamp.\n--- Page 4 ---\nLast words.\n";
        let pages = page_texts(gaps, 5)?;
        let empty: Vec<bool> = pages.iter().map(String::is_empty).collect();
        assert_eq!(empty, [true, false, true, false, true], "{pages:?}");
        let all = read(gaps, 5, &ContentSelector::PageRange { start: 1, end: 5 })?;
        assert_eq!(all.text, gaps);
        let outline = build_local_structure(
            &document("--- Page 1 ---\na\n--- Page 3 ---\n# End\nb", 3),
            "t",
        );
        let end = outline.sections.last().and_then(|s| s.page_start);
        assert_eq!(end, Some(3));
        Ok(())
    }

    #[test]
    fn a_marker_somebody_typed_hides_nothing() -> Result<(), LocalReadError> {
        for (content, pages) in [
            // Inside a text, so the pages are the estimate.
            ("One.\n\nTwo.\n--- Page 9 ---\nThree.\n\nFour.", 2),
            ("Intro.\n--- Page 1 ---\nOne.\n\n--- Page 2 ---\nTwo.", 2),
            // At its start, with numbers that cannot be pages of it.
            ("--- Page 7 ---\nOne.\n\nTwo.", 2),
            (
                "--- Page 1 ---\nOne.\n--- Page 9 ---\nTwo.\n--- Page 0 ---\nThree.",
                2,
            ),
            // In the middle of a page, before and after the real one.
            (
                "--- Page 1 ---\nOne.\n--- Page 2 ---\nTwo.\n--- Page 1 ---\nThree.\n--- Page 2 ---\nFour.",
                2,
            ),
            (
                "--- Page 1 ---\nSays --- Page 2 --- here.\n--- Page 2 ---\nTwo.",
                2,
            ),
            ("--- Page 99999999999999999999 ---\nOne.", 2),
        ] {
            let words = |text: &str| {
                let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
                words
            };
            let joined = page_texts(content, pages)?.join("\n");
            assert_eq!(words(&joined), words(content), "{content:?}");
            let shown = split_pages(content, pages).join("\n");
            assert_eq!(words(&shown), words(content), "{content:?}");
        }
        let inline = page_texts(
            "--- Page 1 ---\nSays --- Page 2 --- here.\n--- Page 2 ---\nTwo.",
            2,
        )?;
        assert_eq!(
            inline.last().map(String::as_str),
            Some("--- Page 2 ---\nTwo.")
        );
        Ok(())
    }

    /// Follows the cursors from `selector` to the end and returns the texts in order.
    fn follow(content: &str, selector: ContentSelector) -> Result<Vec<String>, LocalReadError> {
        let (document, mut selector) = (document(content, 4), selector);
        let mut texts = Vec::new();
        loop {
            let part = read_local(&document, &selector, Some(MIN_READ_CHARS))?;
            assert_eq!(part.truncated, part.next_cursor.is_some());
            texts.push(part.text);
            match part.next_cursor {
                Some(cursor) => selector = ContentSelector::Cursor(cursor),
                None => return Ok(texts),
            }
        }
    }

    #[test]
    fn cursors_give_the_rest_of_the_selection_once_on_character_boundaries()
    -> Result<(), LocalReadError> {
        // Characters of one to four bytes, at every alignment to the 500-character cut.
        let first = format!("# Satu\n{}\n", "aé漢🦀b".repeat(333));
        let content = format!("{first}# Dua\n{}", "ok ".repeat(700));
        let whole = follow(&content, ContentSelector::Whole)?;
        assert!(whole.len() > 3);
        assert_eq!(whole.concat(), content);
        assert!(whole.iter().all(|text| text.chars().count() <= 500));
        let section = follow(&content, ContentSelector::Section("sec-1".to_owned()))?;
        assert!(section.len() > 1);
        assert_eq!(section.concat(), first);
        Ok(())
    }

    #[test]
    fn a_cursor_works_only_for_the_text_it_was_made_for() -> Result<(), LocalReadError> {
        let content = "é".repeat(800);
        let cursor = read_local(&document(&content, 1), &ContentSelector::Whole, Some(500))?
            .next_cursor
            .unwrap_or_default();
        let at = |content: &str, cursor: &str| {
            read(content, 1, &ContentSelector::Cursor(cursor.to_owned()))
        };
        assert_eq!(at(&content, &cursor)?.text.chars().count(), 300);
        let tag = cursor.rsplit('.').next().unwrap_or_default();
        for bad in [
            String::new(),
            "rkb-cursor".to_owned(),
            format!("1.10.{tag}"),
            format!("10.10.{tag}"),
            format!("12.10.{tag}"),
            format!("0.99999.{tag}"),
            format!("-2.10.{tag}"),
            "0.10.0000000000000000".to_owned(),
        ] {
            assert_eq!(
                at(&content, &bad).err(),
                Some(LocalReadError::InvalidCursor),
                "{bad}"
            );
        }
        let changed = format!("{content}!");
        assert_eq!(
            at(&changed, &cursor).err(),
            Some(LocalReadError::InvalidCursor)
        );
        Ok(())
    }

    #[test]
    fn one_end_of_a_range_is_enough() {
        let query = |page_start, page_end| {
            let query = KbContentQuery {
                page_start,
                page_end,
                ..KbContentQuery::default()
            };
            format!("{:?}", query.selector())
        };
        assert_eq!(query(Some(2), None), "PageRange { start: 2, end: 2 }");
        assert_eq!(query(None, Some(2)), "PageRange { start: 1, end: 2 }");
        assert_eq!(query(None, None), "Whole");
    }
}
