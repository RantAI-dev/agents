//! Structured slide model shared by HTML preview, `pptxgenjs` and LibreOffice round-trip.

use agents_kernel::FieldError;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub const MIN_SLIDES: usize = 1;
pub const MAX_SLIDES: usize = 40;
pub const MAX_BULLETS_PER_SLIDE: usize = 8;
pub const MAX_BULLET_WORDS: usize = 14;
pub const SUPPORTED_ASPECT_RATIO: &str = "16:9";
pub const SUPPORTED_THEMES: &[&str] = &["default", "corporate"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlideLayoutKind {
    Title,
    Bullets,
    TwoColumn,
    Metric,
    Diagram,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeckDocument {
    pub title: String,
    pub theme_id: String,
    pub aspect_ratio: String,
    pub slides: Vec<DeckSlide>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum VisualFit {
    #[default]
    Contain,
    Cover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum VisualPosition {
    Left,
    #[default]
    Right,
    Background,
}

/// One optional slide visual (P0: at most one slot per slide). `ref` is a turn/version asset
/// handle or an approved built-in catalog key; the server resolves it before rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeckVisual {
    #[serde(rename = "ref")]
    pub asset_ref: String,
    #[serde(default)]
    pub alt: String,
    #[serde(default)]
    pub fit: VisualFit,
    #[serde(default)]
    pub position: VisualPosition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeckSlide {
    pub slide_number: u32,
    pub layout_kind: SlideLayoutKind,
    pub heading: String,
    pub bullets: Vec<String>,
    pub speaker_notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual: Option<DeckVisual>,
}

/// Whether a deck visual reference has the shape of an asset handle or a built-in key.
/// Catalog membership for `icon:` keys is checked server-side against the pinned catalog.
#[must_use]
pub fn is_valid_visual_ref(value: &str) -> bool {
    if let Some(rest) = value.strip_prefix("asset:a") {
        if rest.is_empty() || rest.len() > 6 {
            return false;
        }
        let mut bytes = rest.bytes();
        return bytes
            .next()
            .is_some_and(|first| first != b'0' && first.is_ascii_digit())
            && bytes.all(|byte| byte.is_ascii_digit());
    }
    let Some(rest) = value.strip_prefix("icon:") else {
        return false;
    };
    if rest.is_empty() || rest.len() > 120 {
        return false;
    }
    let Some((family, name)) = rest.split_once('/') else {
        return false;
    };
    !family.is_empty()
        && !name.is_empty()
        && !name.starts_with('/')
        && rest.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'/')
        })
}

/// Splits a metric bullet into value and label the way the web player does: on a spaced
/// `—`/`–`/`-`/`|`, on `: `, or before the label words following a leading value that
/// contains a digit. A bullet with none of those is all value and no label.
#[must_use]
pub fn split_metric(bullet: &str) -> (String, String) {
    let bytes: Vec<(usize, char)> = bullet.char_indices().collect();
    for (pos, (start, ch)) in bytes.iter().enumerate() {
        // `:\s+`
        if *ch == ':' {
            let mut end = pos + 1;
            let mut saw_space = false;
            while let Some((_, c)) = bytes.get(end) {
                if !c.is_whitespace() {
                    break;
                }
                saw_space = true;
                end += 1;
            }
            if saw_space {
                let label_at = bytes.get(end).map_or(bullet.len(), |(at, _)| *at);
                return (
                    bullet[..*start].trim().to_owned(),
                    bullet[label_at..].trim().to_owned(),
                );
            }
        }
        // `\s+[—–|-]\s+`
        if ch.is_whitespace() {
            let mut sep_at = pos;
            while let Some((_, c)) = bytes.get(sep_at) {
                if !c.is_whitespace() {
                    break;
                }
                sep_at += 1;
            }
            if let Some((_, sep)) = bytes.get(sep_at)
                && matches!(sep, '—' | '–' | '-' | '|')
            {
                let mut end = sep_at + 1;
                let mut saw_space = false;
                while let Some((_, c)) = bytes.get(end) {
                    if !c.is_whitespace() {
                        break;
                    }
                    saw_space = true;
                    end += 1;
                }
                if saw_space {
                    let label_at = bytes.get(end).map_or(bullet.len(), |(at, _)| *at);
                    return (
                        bullet[..*start].trim().to_owned(),
                        bullet[label_at..].trim().to_owned(),
                    );
                }
            }
        }
    }
    let trimmed = bullet.trim();
    if let Some((lead, rest)) = trimmed.split_once(char::is_whitespace)
        && lead.chars().any(|c| c.is_ascii_digit())
        && !rest.trim().is_empty()
    {
        return (lead.to_owned(), rest.trim().to_owned());
    }
    (trimmed.to_owned(), String::new())
}

fn is_column_marker(bullet: &str) -> bool {
    let trimmed = bullet.trim();
    trimmed == "||" || (trimmed.len() >= 3 && trimmed.bytes().all(|c| c == b'-'))
}

/// Splits two-column bullets on an explicit `---`/`||` marker line, otherwise down the
/// middle (the first column taking the extra line). The marker itself never renders.
#[must_use]
pub fn split_columns(bullets: &[String]) -> (&[String], &[String]) {
    match bullets.iter().position(|b| is_column_marker(b)) {
        Some(at) => (
            bullets.get(..at).unwrap_or(&[]),
            bullets.get(at + 1..).unwrap_or(&[]),
        ),
        None => {
            let half = bullets.len().div_ceil(2);
            (
                bullets.get(..half).unwrap_or(&[]),
                bullets.get(half..).unwrap_or(&[]),
            )
        }
    }
}

/// Splits a metric slide into value and label cards and the lines shown as notes under them. A line
/// without a label ("Measured in October") is a note.
#[must_use]
pub fn split_metrics(bullets: &[String]) -> (Vec<(String, String)>, Vec<&str>) {
    let mut metrics = Vec::new();
    let mut notes = Vec::new();
    for bullet in bullets {
        let (value, label) = split_metric(bullet);
        if value.is_empty() || label.is_empty() {
            notes.push(bullet.trim());
        } else {
            metrics.push((value, label));
        }
    }
    (metrics, notes)
}

/// Field-type diagnostics a typed parse cannot name (for example `speakerNotes: 42`), reported
/// with their JSON Pointer before deserialising into [`DeckDocument`].
#[must_use]
pub fn deck_raw_diagnostics(value: &serde_json::Value) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(slides) = value.get("slides").and_then(serde_json::Value::as_array) else {
        return errors;
    };
    for (index, slide) in slides.iter().enumerate() {
        if let Some(notes) = slide.get("speakerNotes")
            && !notes.is_null()
            && !notes.is_string()
        {
            errors.push(format!("/slides/{index}/speakerNotes must be a string."));
        }
    }
    errors
}

/// Validates the deck before rendering; every problem is returned in one pass.
///
/// # Errors
/// Returns one `FieldError` per failed constraint.
pub fn validate_deck(deck: &DeckDocument) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    if deck.title.trim().is_empty() {
        errors.push(FieldError::new(
            "/title",
            "non_empty",
            "Deck title must not be empty.",
        ));
    }
    if deck.aspect_ratio.trim() != SUPPORTED_ASPECT_RATIO {
        errors.push(FieldError::new(
            "/aspectRatio",
            "unsupported",
            "Deck aspect ratio must be 16:9.",
        ));
    }
    let theme = deck.theme_id.trim();
    if !SUPPORTED_THEMES.contains(&theme) {
        errors.push(FieldError::new(
            "/themeId",
            "unsupported",
            "Deck theme id must be default or corporate.",
        ));
    }
    if !(MIN_SLIDES..=MAX_SLIDES).contains(&deck.slides.len()) {
        errors.push(FieldError::new(
            "/slides",
            "range",
            "A deck must contain between 1 and 40 slides.",
        ));
    }
    for (index, slide) in deck.slides.iter().enumerate() {
        if slide.heading.trim().is_empty() {
            errors.push(FieldError::new(
                format!("/slides/{index}/heading"),
                "non_empty",
                "Slide heading must not be empty.",
            ));
        }
        let needed = match slide.layout_kind {
            SlideLayoutKind::Title => 0,
            SlideLayoutKind::TwoColumn => 2,
            SlideLayoutKind::Bullets | SlideLayoutKind::Metric | SlideLayoutKind::Diagram => 1,
        };
        // The line between two columns is layout, not content.
        let marker = slide.layout_kind == SlideLayoutKind::TwoColumn
            && slide.bullets.iter().any(|b| is_column_marker(b));
        let count = slide.bullets.len() - usize::from(marker);
        if count < needed
            || slide.bullets.iter().any(|b| b.trim().is_empty())
            || (slide.layout_kind == SlideLayoutKind::Metric
                && split_metrics(&slide.bullets).0.is_empty())
        {
            errors.push(FieldError::new(
                format!("/slides/{index}/bullets"),
                "invalid_bullets",
                "This layout needs non-empty bullets; a metric slide needs at least one value with a label (\"42%: growth\").",
            ));
        }
        if count > MAX_BULLETS_PER_SLIDE {
            errors.push(FieldError::new(
                format!("/slides/{index}/bullets"),
                "too_many_bullets",
                "A slide may contain at most 8 bullets.",
            ));
        }
        if slide
            .bullets
            .iter()
            .any(|b| b.split_whitespace().count() > MAX_BULLET_WORDS)
        {
            errors.push(FieldError::new(
                format!("/slides/{index}/bullets"),
                "too_long",
                "A bullet may contain at most 14 words.",
            ));
        }
        let expected = u32::try_from(index).unwrap_or(u32::MAX).saturating_add(1);
        if slide.slide_number != expected {
            errors.push(FieldError::new(
                format!("/slides/{index}/slideNumber"),
                "sequential",
                "Slide numbers must be sequential 1-based positions.",
            ));
        }
        if let Some(visual) = &slide.visual {
            let raw = visual.asset_ref.trim();
            if raw.is_empty() {
                errors.push(FieldError::new(
                    format!("/slides/{index}/visual/ref"),
                    "non_empty",
                    "Slide visual must reference an asset handle or built-in key.",
                ));
            } else if !is_valid_visual_ref(raw) {
                errors.push(FieldError::new(
                    format!("/slides/{index}/visual/ref"),
                    "unsupported",
                    "Slide visual ref must be an asset:aN handle or a built-in catalog key.",
                ));
            }
            if visual.alt.chars().count() > 300 {
                errors.push(FieldError::new(
                    format!("/slides/{index}/visual/alt"),
                    "too_long",
                    "Slide visual alt text may contain at most 300 characters.",
                ));
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slide(number: u32, kind: SlideLayoutKind) -> DeckSlide {
        let bullets = if kind == SlideLayoutKind::Metric {
            vec!["42%: growth".to_owned()]
        } else {
            vec!["first".to_owned()]
        };
        DeckSlide {
            slide_number: number,
            layout_kind: kind,
            heading: format!("Slide {number}"),
            bullets,
            speaker_notes: Some("notes".to_owned()),
            visual: None,
        }
    }

    fn sample_deck() -> DeckDocument {
        let mut two_col = slide(3, SlideLayoutKind::TwoColumn);
        two_col.bullets = vec!["left".to_owned(), "right".to_owned()];
        DeckDocument {
            title: "Quarterly review".to_owned(),
            theme_id: "corporate".to_owned(),
            aspect_ratio: "16:9".to_owned(),
            slides: vec![
                slide(1, SlideLayoutKind::Title),
                slide(2, SlideLayoutKind::Bullets),
                two_col,
                slide(4, SlideLayoutKind::Metric),
                slide(5, SlideLayoutKind::Diagram),
            ],
        }
    }

    fn fields(err: Vec<FieldError>) -> Vec<String> {
        err.into_iter().map(|e| e.field).collect()
    }

    fn validate_fields(deck: &DeckDocument) -> Vec<String> {
        match validate_deck(deck) {
            Ok(()) => Vec::new(),
            Err(errors) => fields(errors),
        }
    }

    #[test]
    fn valid_deck_passes() {
        assert_eq!(validate_deck(&sample_deck()), Ok(()));
    }

    #[test]
    fn title_must_not_be_blank() {
        let mut deck = sample_deck();
        deck.title = "   ".to_owned();
        assert_eq!(validate_fields(&deck), vec!["/title".to_owned()]);
    }

    #[test]
    fn slide_count_must_be_one_to_forty() {
        let mut deck = sample_deck();
        deck.slides = Vec::new();
        assert_eq!(validate_fields(&deck), vec!["/slides".to_owned()]);

        let mut deck = sample_deck();
        deck.slides = (1..=41)
            .map(|n| slide(n, SlideLayoutKind::Bullets))
            .collect();
        assert_eq!(validate_fields(&deck), vec!["/slides".to_owned()]);

        let mut deck = sample_deck();
        deck.slides = (1..=40)
            .map(|n| slide(n, SlideLayoutKind::Bullets))
            .collect();
        assert_eq!(validate_deck(&deck), Ok(()));
    }

    #[test]
    fn bullets_are_capped_at_eight_per_slide() {
        let mut deck = sample_deck();
        if let Some(first) = deck.slides.first_mut() {
            first.bullets = (1..=8).map(|n| format!("bullet {n}")).collect();
        }
        assert_eq!(validate_deck(&deck), Ok(()));

        let mut deck = sample_deck();
        if let Some(first) = deck.slides.first_mut() {
            first.bullets = (1..=9).map(|n| format!("bullet {n}")).collect();
        }
        assert_eq!(validate_fields(&deck), vec!["/slides/0/bullets".to_owned()]);
    }

    #[test]
    fn the_column_marker_is_not_counted_as_a_bullet() {
        let columns = |left: usize, right: usize| {
            let mut deck = sample_deck();
            if let Some(slide) = deck.slides.get_mut(2) {
                slide.bullets = (1..=left).map(|n| format!("left {n}")).collect();
                slide.bullets.push("---".to_owned());
                slide
                    .bullets
                    .extend((1..=right).map(|n| format!("right {n}")));
            }
            validate_fields(&deck)
        };
        assert!(columns(4, 4).is_empty());
        assert_eq!(columns(5, 4), vec!["/slides/2/bullets".to_owned()]);
        assert_eq!(columns(1, 0), vec!["/slides/2/bullets".to_owned()]);
    }

    #[test]
    fn slide_numbers_must_be_sequential_and_one_based() {
        let mut deck = sample_deck();
        deck.slides = vec![slide(2, SlideLayoutKind::Title)];
        assert_eq!(
            validate_fields(&deck),
            vec!["/slides/0/slideNumber".to_owned()]
        );

        let mut deck = sample_deck();
        deck.slides = vec![
            slide(1, SlideLayoutKind::Title),
            slide(3, SlideLayoutKind::Bullets),
        ];
        assert_eq!(
            validate_fields(&deck),
            vec!["/slides/1/slideNumber".to_owned()]
        );
    }

    #[test]
    fn all_deck_violations_are_reported_together() {
        let mut deck = sample_deck();
        deck.title = String::new();
        deck.slides = (1..=41)
            .map(|n| slide(n, SlideLayoutKind::Bullets))
            .collect();
        if let Some(first) = deck.slides.first_mut() {
            first.slide_number = 0;
            first.bullets = (1..=9).map(|n| format!("bullet {n}")).collect();
        }
        assert_eq!(
            validate_fields(&deck),
            vec![
                "/title".to_owned(),
                "/slides".to_owned(),
                "/slides/0/bullets".to_owned(),
                "/slides/0/slideNumber".to_owned(),
            ]
        );
    }

    #[test]
    fn aspect_ratio_must_be_sixteen_nine() {
        let mut deck = sample_deck();
        deck.aspect_ratio = "21:9".to_owned();
        assert_eq!(validate_fields(&deck), vec!["/aspectRatio".to_owned()]);
        deck.aspect_ratio = String::new();
        assert_eq!(validate_fields(&deck), vec!["/aspectRatio".to_owned()]);
        deck.aspect_ratio = "4:3".to_owned();
        assert_eq!(validate_fields(&deck), vec!["/aspectRatio".to_owned()]);
        deck.aspect_ratio = "16:9".to_owned();
        assert_eq!(validate_deck(&deck), Ok(()));
    }

    #[test]
    fn theme_id_must_be_a_known_slug() {
        let mut deck = sample_deck();
        deck.theme_id = "  ".to_owned();
        assert_eq!(validate_fields(&deck), vec!["/themeId".to_owned()]);
        deck.theme_id = "Corporate Dark!".to_owned();
        assert_eq!(validate_fields(&deck), vec!["/themeId".to_owned()]);
        deck.theme_id = "minimal-dark_2".to_owned();
        assert_eq!(validate_fields(&deck), vec!["/themeId".to_owned()]);
        deck.theme_id = "default".to_owned();
        assert_eq!(validate_deck(&deck), Ok(()));
        deck.theme_id = "corporate".to_owned();
        assert_eq!(validate_deck(&deck), Ok(()));
    }

    #[test]
    fn bullets_are_at_most_fourteen_words() {
        let mut deck = sample_deck();
        if let Some(slide) = deck.slides.get_mut(1) {
            slide.bullets = vec![
                (1..=14)
                    .map(|n| format!("w{n}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            ];
        }
        assert_eq!(validate_deck(&deck), Ok(()));
        if let Some(slide) = deck.slides.get_mut(1) {
            slide.bullets = vec![
                (1..=15)
                    .map(|n| format!("w{n}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            ];
        }
        assert_eq!(validate_fields(&deck), vec!["/slides/1/bullets".to_owned()]);
    }

    #[test]
    fn raw_speaker_notes_must_be_a_string_or_null() {
        let value = serde_json::json!({
            "title": "T", "themeId": "default", "aspectRatio": "16:9",
            "slides": [{"slideNumber": 1, "layoutKind": "title", "heading": "H",
                        "bullets": [], "speakerNotes": 42}]
        });
        assert_eq!(
            deck_raw_diagnostics(&value),
            vec!["/slides/0/speakerNotes must be a string.".to_owned()]
        );
        let good = serde_json::json!({
            "title": "T", "themeId": "default", "aspectRatio": "16:9",
            "slides": [{"slideNumber": 1, "layoutKind": "title", "heading": "H",
                        "bullets": [], "speakerNotes": "notes"}]
        });
        assert!(deck_raw_diagnostics(&good).is_empty());
    }

    #[test]
    fn every_slide_heading_must_be_non_empty() {
        let mut deck = sample_deck();
        if let Some(slide) = deck.slides.get_mut(1) {
            slide.heading = "   ".to_owned();
        }
        assert_eq!(validate_fields(&deck), vec!["/slides/1/heading".to_owned()]);
    }

    #[test]
    fn layouts_that_need_bullets_require_them() {
        let mut deck = sample_deck();
        if let Some(slide) = deck.slides.get_mut(1) {
            slide.bullets = Vec::new();
        }
        assert_eq!(validate_fields(&deck), vec!["/slides/1/bullets".to_owned()]);
        // A title slide may carry no subtitle bullet.
        let mut deck = sample_deck();
        if let Some(slide) = deck.slides.first_mut() {
            slide.bullets = Vec::new();
        }
        assert_eq!(validate_deck(&deck), Ok(()));
    }

    #[test]
    fn a_metric_slide_needs_one_line_with_a_value_and_a_label() {
        let mut deck = sample_deck();
        if let Some(slide) = deck.slides.get_mut(3) {
            slide.bullets = vec!["Profit".to_owned()];
        }
        assert_eq!(validate_fields(&deck), vec!["/slides/3/bullets".to_owned()]);
        let mut deck = sample_deck();
        if let Some(slide) = deck.slides.get_mut(3) {
            slide.bullets = vec![
                "42%: growth".to_owned(),
                "100 - users".to_owned(),
                "42% — Activation".to_owned(),
                "3x faster".to_owned(),
                "Measured in October".to_owned(),
            ];
        }
        assert_eq!(validate_deck(&deck), Ok(()));
    }

    #[test]
    fn metric_and_column_splitting_match_the_web_player() {
        let pair = |s: &str| split_metric(s);
        let owned_pair = |v: &str, l: &str| (v.to_owned(), l.to_owned());
        assert_eq!(pair("42% — Activation"), owned_pair("42%", "Activation"));
        assert_eq!(pair("Rp 1.2B: Revenue"), owned_pair("Rp 1.2B", "Revenue"));
        assert_eq!(pair("3x faster"), owned_pair("3x", "faster"));
        assert_eq!(pair("Profit"), owned_pair("Profit", ""));
        assert_eq!(pair("100 - users"), owned_pair("100", "users"));
        assert_eq!(pair("42%: growth"), owned_pair("42%", "growth"));

        let owned = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let abc = owned(&["a", "b", "c"]);
        let (left, right) = split_columns(&abc);
        assert_eq!(left, owned(&["a", "b"]).as_slice());
        assert_eq!(right, owned(&["c"]).as_slice());
        let piped = owned(&["a", "||", "b", "c"]);
        let (left, right) = split_columns(&piped);
        assert_eq!(left, owned(&["a"]).as_slice());
        assert_eq!(right, owned(&["b", "c"]).as_slice());
        let dashed = owned(&["a", " --- ", "b"]);
        let (left, right) = split_columns(&dashed);
        assert_eq!(left, owned(&["a"]).as_slice());
        assert_eq!(right, owned(&["b"]).as_slice());
    }

    #[test]
    fn blank_bullet_lines_are_rejected() {
        let mut deck = sample_deck();
        if let Some(slide) = deck.slides.get_mut(1) {
            slide.bullets = vec!["  ".to_owned()];
        }
        assert_eq!(validate_fields(&deck), vec!["/slides/1/bullets".to_owned()]);
    }

    #[test]
    fn visual_defaults_to_contain_on_the_right_and_validates_its_ref() {
        let wire = r#"{"title":"T","themeId":"default","aspectRatio":"16:9","slides":[{"slideNumber":1,"layoutKind":"title","heading":"H","bullets":[],"speakerNotes":null,"visual":{"ref":"asset:a2","alt":"Shot"}}]}"#;
        let parsed: Result<DeckDocument, _> = serde_json::from_str(wire);
        assert!(
            parsed.is_ok(),
            "visual deck fixture must parse: {:?}",
            parsed.err()
        );
        let Ok(deck) = parsed else { return };
        let visual = deck.slides.first().and_then(|s| s.visual.as_ref());
        assert_eq!(
            visual.map(|v| (v.fit, v.position)),
            Some((VisualFit::Contain, VisualPosition::Right))
        );
        assert_eq!(validate_deck(&deck), Ok(()));

        let mut bad = sample_deck();
        if let Some(slide) = bad.slides.first_mut() {
            slide.visual = Some(DeckVisual {
                asset_ref: "https://evil.test/a.png".to_owned(),
                alt: String::new(),
                fit: VisualFit::Contain,
                position: VisualPosition::Right,
            });
        }
        assert_eq!(
            validate_fields(&bad),
            vec!["/slides/0/visual/ref".to_owned()]
        );
        let mut blank = sample_deck();
        if let Some(slide) = blank.slides.first_mut() {
            slide.visual = Some(DeckVisual {
                asset_ref: "   ".to_owned(),
                alt: String::new(),
                fit: VisualFit::Cover,
                position: VisualPosition::Left,
            });
        }
        assert_eq!(
            validate_fields(&blank),
            vec!["/slides/0/visual/ref".to_owned()]
        );
        assert!(is_valid_visual_ref("asset:a2"));
        assert!(is_valid_visual_ref("icon:lucide/search"));
        assert!(!is_valid_visual_ref("asset:a0"));
        assert!(!is_valid_visual_ref("icon:lucide/"));
    }

    #[test]
    fn wire_json_uses_camel_case_and_snake_case_enum() {
        let mut deck = sample_deck();
        deck.slides = vec![slide(1, SlideLayoutKind::TwoColumn)];
        let wire = serde_json::to_string(&deck).unwrap_or_default();
        let decoded: Result<DeckDocument, _> = serde_json::from_str(&wire);
        assert_eq!(decoded.ok(), Some(deck.clone()));

        let value = serde_json::to_value(&deck).unwrap_or(serde_json::Value::Null);
        assert_eq!(
            value.get("themeId").and_then(|v| v.as_str()),
            Some("corporate")
        );
        assert_eq!(
            value.get("aspectRatio").and_then(|v| v.as_str()),
            Some("16:9")
        );
        let slides = value.get("slides").and_then(|v| v.as_array());
        assert!(
            slides.is_some_and(|items| items.first().is_some_and(|first| {
                first.get("slideNumber").and_then(|v| v.as_u64()) == Some(1)
                    && first.get("layoutKind").and_then(|v| v.as_str()) == Some("two_column")
                    && first.get("speakerNotes").and_then(|v| v.as_str()) == Some("notes")
            }))
        );
        let unknown: Result<DeckDocument, _> = serde_json::from_str(
            r#"{"title":"t","themeId":"x","aspectRatio":"16:9","slides":[],"extra":true}"#,
        );
        assert!(unknown.is_err());
    }
}
