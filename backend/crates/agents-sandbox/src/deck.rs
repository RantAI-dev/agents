//! Structured slide model shared by HTML preview, `pptxgenjs` and LibreOffice round-trip.

use agents_kernel::FieldError;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub const MIN_SLIDES: usize = 1;
pub const MAX_SLIDES: usize = 40;
pub const MAX_BULLETS_PER_SLIDE: usize = 8;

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeckSlide {
    pub slide_number: u32,
    pub layout_kind: SlideLayoutKind,
    pub heading: String,
    pub bullets: Vec<String>,
    pub speaker_notes: Option<String>,
}

/// A metric bullet renders as a value card plus its label, split on `:` or ` - `.
fn is_metric_line(line: &str) -> bool {
    let (value, label) = match line.split_once(':').or_else(|| line.split_once(" - ")) {
        Some(pair) => pair,
        None => return false,
    };
    !value.trim().is_empty() && !label.trim().is_empty()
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
    if !matches!(deck.aspect_ratio.trim(), "16:9" | "4:3") {
        errors.push(FieldError::new(
            "/aspectRatio",
            "unsupported",
            "Deck aspect ratio must be 16:9 or 4:3.",
        ));
    }
    let theme = deck.theme_id.trim();
    if theme.is_empty()
        || !theme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        errors.push(FieldError::new(
            "/themeId",
            "invalid_slug",
            "Deck theme id must be a non-empty slug.",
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
        if slide.bullets.len() < needed
            || slide.bullets.iter().any(|b| b.trim().is_empty())
            || (slide.layout_kind == SlideLayoutKind::Metric
                && slide.bullets.iter().any(|b| !is_metric_line(b)))
        {
            errors.push(FieldError::new(
                format!("/slides/{index}/bullets"),
                "invalid_bullets",
                "This layout needs non-empty bullets; a metric line needs a value and a label (\"42%: growth\").",
            ));
        }
        if slide.bullets.len() > MAX_BULLETS_PER_SLIDE {
            errors.push(FieldError::new(
                format!("/slides/{index}/bullets"),
                "too_many_bullets",
                "A slide may contain at most 8 bullets.",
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
    fn aspect_ratio_must_be_a_supported_ratio() {
        let mut deck = sample_deck();
        deck.aspect_ratio = "21:9".to_owned();
        assert_eq!(validate_fields(&deck), vec!["/aspectRatio".to_owned()]);
        deck.aspect_ratio = String::new();
        assert_eq!(validate_fields(&deck), vec!["/aspectRatio".to_owned()]);
        deck.aspect_ratio = "4:3".to_owned();
        assert_eq!(validate_deck(&deck), Ok(()));
    }

    #[test]
    fn theme_id_must_be_a_non_empty_slug() {
        let mut deck = sample_deck();
        deck.theme_id = "  ".to_owned();
        assert_eq!(validate_fields(&deck), vec!["/themeId".to_owned()]);
        deck.theme_id = "Corporate Dark!".to_owned();
        assert_eq!(validate_fields(&deck), vec!["/themeId".to_owned()]);
        deck.theme_id = "minimal-dark_2".to_owned();
        assert_eq!(validate_deck(&deck), Ok(()));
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
    fn metric_lines_need_a_value_and_a_label() {
        let mut deck = sample_deck();
        if let Some(slide) = deck.slides.get_mut(3) {
            slide.bullets = vec!["42 percent".to_owned()];
        }
        assert_eq!(validate_fields(&deck), vec!["/slides/3/bullets".to_owned()]);
        let mut deck = sample_deck();
        if let Some(slide) = deck.slides.get_mut(3) {
            slide.bullets = vec!["42%: growth".to_owned(), "100 - users".to_owned()];
        }
        assert_eq!(validate_deck(&deck), Ok(()));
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
