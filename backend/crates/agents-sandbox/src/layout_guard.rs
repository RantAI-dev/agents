//! Layout Guard: hard-fail Prism previews on JS errors, overflow and unready fonts.

use serde::{Deserialize, Serialize};
use thiserror::Error;
use utoipa::ToSchema;

/// Browser-side audit collected after `document.fonts.ready`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayoutAuditReport {
    pub fonts_ready: bool,
    pub console_errors: Vec<String>,
    pub uncaught_exceptions: Vec<String>,
    pub horizontal_overflow_px: i32,
    pub clipped_elements: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, Error)]
#[serde(rename_all = "snake_case")]
pub enum LayoutViolation {
    #[error("document fonts are not ready")]
    FontsNotReady,
    #[error("browser console error: {0}")]
    ConsoleError(String),
    #[error("uncaught JavaScript exception: {0}")]
    UncaughtException(String),
    #[error("horizontal overflow of {0}px")]
    HorizontalOverflow(i32),
    #[error("clipped element: {0}")]
    ClippedElement(String),
}

/// Returns every violation found, not just the first, so callers can fix a preview in one pass.
pub fn evaluate_layout_guard(report: &LayoutAuditReport) -> Result<(), Vec<LayoutViolation>> {
    let mut violations = Vec::new();
    if !report.fonts_ready {
        violations.push(LayoutViolation::FontsNotReady);
    }
    violations.extend(
        report
            .console_errors
            .iter()
            .cloned()
            .map(LayoutViolation::ConsoleError),
    );
    violations.extend(
        report
            .uncaught_exceptions
            .iter()
            .cloned()
            .map(LayoutViolation::UncaughtException),
    );
    if report.horizontal_overflow_px > 0 {
        violations.push(LayoutViolation::HorizontalOverflow(
            report.horizontal_overflow_px,
        ));
    }
    violations.extend(
        report
            .clipped_elements
            .iter()
            .cloned()
            .map(LayoutViolation::ClippedElement),
    );
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean() -> LayoutAuditReport {
        LayoutAuditReport {
            fonts_ready: true,
            ..LayoutAuditReport::default()
        }
    }

    #[test]
    fn clean_report_passes() {
        assert_eq!(evaluate_layout_guard(&clean()), Ok(()));
    }

    #[test]
    fn unready_fonts_hard_fail() {
        let report = LayoutAuditReport::default();
        assert_eq!(
            evaluate_layout_guard(&report),
            Err(vec![LayoutViolation::FontsNotReady])
        );
    }

    #[test]
    fn console_error_and_uncaught_exception_hard_fail() {
        let mut report = clean();
        report.console_errors.push("403 resource".to_owned());
        assert_eq!(
            evaluate_layout_guard(&report),
            Err(vec![LayoutViolation::ConsoleError(
                "403 resource".to_owned()
            )])
        );

        let mut report = clean();
        report
            .uncaught_exceptions
            .push("TypeError: undefined".to_owned());
        assert_eq!(
            evaluate_layout_guard(&report),
            Err(vec![LayoutViolation::UncaughtException(
                "TypeError: undefined".to_owned()
            )])
        );
    }

    #[test]
    fn positive_overflow_and_clipping_hard_fail() {
        let mut report = clean();
        report.horizontal_overflow_px = 18;
        assert_eq!(
            evaluate_layout_guard(&report),
            Err(vec![LayoutViolation::HorizontalOverflow(18)])
        );

        let mut report = clean();
        report.clipped_elements.push("#hero".to_owned());
        assert_eq!(
            evaluate_layout_guard(&report),
            Err(vec![LayoutViolation::ClippedElement("#hero".to_owned())])
        );
    }

    #[test]
    fn zero_or_negative_overflow_is_not_a_violation() {
        let mut report = clean();
        report.horizontal_overflow_px = 0;
        assert_eq!(evaluate_layout_guard(&report), Ok(()));
        report.horizontal_overflow_px = -4;
        assert_eq!(evaluate_layout_guard(&report), Ok(()));
    }

    #[test]
    fn every_violation_is_returned_in_a_single_pass() {
        let report = LayoutAuditReport {
            fonts_ready: false,
            console_errors: vec!["console a".to_owned(), "console b".to_owned()],
            uncaught_exceptions: vec!["boom".to_owned()],
            horizontal_overflow_px: 24,
            clipped_elements: vec!["#hero".to_owned(), ".card".to_owned()],
        };
        assert_eq!(
            evaluate_layout_guard(&report),
            Err(vec![
                LayoutViolation::FontsNotReady,
                LayoutViolation::ConsoleError("console a".to_owned()),
                LayoutViolation::ConsoleError("console b".to_owned()),
                LayoutViolation::UncaughtException("boom".to_owned()),
                LayoutViolation::HorizontalOverflow(24),
                LayoutViolation::ClippedElement("#hero".to_owned()),
                LayoutViolation::ClippedElement(".card".to_owned()),
            ])
        );
    }

    #[test]
    fn report_wire_json_is_camel_case_and_round_trips() {
        let report = LayoutAuditReport {
            fonts_ready: true,
            console_errors: vec!["console a".to_owned()],
            uncaught_exceptions: Vec::new(),
            horizontal_overflow_px: 7,
            clipped_elements: vec![".card".to_owned()],
        };
        let wire = serde_json::to_string(&report).unwrap_or_default();
        let decoded: Result<LayoutAuditReport, _> = serde_json::from_str(&wire);
        assert_eq!(decoded.ok(), Some(report.clone()));

        let value = serde_json::to_value(&report).unwrap_or(serde_json::Value::Null);
        assert_eq!(
            value.get("fontsReady").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(
            value.get("horizontalOverflowPx").and_then(|v| v.as_i64()),
            Some(7)
        );
        assert_eq!(
            value
                .get("consoleErrors")
                .and_then(|v| v.as_array())
                .map(Vec::len),
            Some(1)
        );
        let unknown: Result<LayoutAuditReport, _> =
            serde_json::from_str(r#"{"fontsReady":true,"bogus":1}"#);
        assert!(unknown.is_err());
    }
}
