//! Build validation for one saved Prism version: what was finally stored is checked after the
//! save commits, outside any transaction, and the outcome is written back beside the version.
//!
//! `checking` is recognisable on the wire, but a check left `checking` by a crash reads back as
//! `unchecked` once it is stale, so no version is stuck being checked for ever. `unchecked`
//! always means we could not check (sandbox unavailable, or a kind with no checker here), never
//! that the author wrote bad source.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::ApiError;
use agents_sandbox::{DeckDocument, SandboxExecError, has_mountable_react_export, validate_deck};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::shared::tenant_tx;
use crate::AppState;

/// How long a `checking` row may sit before it reads as `unchecked`.
const CHECKING_STALE_AFTER_MINUTES: i64 = 10;
const MAX_DIAGNOSTICS: usize = 5;
const MAX_DIAGNOSTIC_CHARS: usize = 240;

#[derive(Debug, Clone)]
pub(crate) struct VersionValidation {
    pub validation_status: String,
    pub validation_diagnostics: Vec<String>,
    pub repair_status: Option<String>,
    pub current_version: Option<i32>,
}

/// One answer artifact saved by a finished turn, handed to the post-commit validation and
/// repair pass so the turn's last frame never waits on either.
#[derive(Debug, Clone)]
pub(crate) struct PendingPrismCheck {
    pub chat_id: Uuid,
    pub message_id: String,
    pub ordinal: i32,
    pub prism_id: Uuid,
    pub version: i32,
    pub run_id: Uuid,
}

#[derive(Debug, Clone)]
pub(crate) struct OccurrenceKey {
    pub chat_id: Uuid,
    pub message_id: String,
    pub ordinal: i32,
}

/// The status a client sees: stored rows written before validation existed, stale `checking`
/// rows, and unknown values all read as `unchecked`.
pub(crate) fn effective_status(
    stored: Option<&str>,
    checked_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> &'static str {
    match stored {
        Some("ok") => "ok",
        Some("invalid") => "invalid",
        Some("checking") => match checked_at {
            Some(at)
                if now.signed_duration_since(at)
                    < TimeDelta::minutes(CHECKING_STALE_AFTER_MINUTES) =>
            {
                "checking"
            }
            _ => "unchecked",
        },
        _ => "unchecked",
    }
}

pub(crate) fn parse_diagnostics(stored: Option<&str>) -> Vec<String> {
    let Some(raw) = stored else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

fn shorten(text: &str) -> String {
    let collapsed: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_DIAGNOSTIC_CHARS)
        .collect();
    collapsed
}

fn finish_diagnostics(mut diagnostics: Vec<String>, body: &str, invalid: bool) -> Vec<String> {
    if invalid && looks_masked(body) {
        diagnostics.push(
            "masked content likely caused this failure: a mask placeholder such as [EMAIL] \
             appears in the stored source"
                .to_owned(),
        );
    }
    diagnostics.truncate(MAX_DIAGNOSTICS);
    diagnostics.into_iter().map(|d| shorten(&d)).collect()
}

/// Whether the stored source carries a guard mask placeholder (`[EMAIL]`, `[PHONE]`, ...), the
/// mark masking leaves where a span was replaced before the source was stored.
pub(crate) fn looks_masked(body: &str) -> bool {
    let mut rest = body;
    while let Some(open) = rest.find('[') {
        let after = rest.get(open.saturating_add(1)..).unwrap_or_default();
        match after.find(']') {
            Some(close) => {
                let token = after.get(..close).unwrap_or_default();
                if token.len() >= 2
                    && token.len() <= 32
                    && token
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                {
                    return true;
                }
                rest = after.get(close.saturating_add(1)..).unwrap_or_default();
            }
            None => return false,
        }
    }
    false
}

#[derive(Debug, Clone)]
pub(crate) struct ValidationOutcome {
    pub status: &'static str,
    pub diagnostics: Vec<String>,
}

fn outcome(status: &'static str, diagnostics: Vec<String>, body: &str) -> ValidationOutcome {
    let invalid = status == "invalid";
    ValidationOutcome {
        status,
        diagnostics: finish_diagnostics(diagnostics, body, invalid),
    }
}

/// Diagnostics for an SVG body: well-formed, with exactly one `<svg>` root element.
#[must_use]
pub fn svg_diagnostics(body: &str) -> Vec<String> {
    let mut diagnostics: Vec<String> = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut roots = 0_usize;
    let mut rest = body;
    while !rest.is_empty() {
        if let Some(after_comment) = rest.strip_prefix("<!--") {
            match after_comment.find("-->") {
                Some(end) => {
                    rest = after_comment
                        .get(end.saturating_add(3)..)
                        .unwrap_or_default();
                }
                None => {
                    diagnostics.push("unterminated XML comment".to_owned());
                    break;
                }
            }
        } else if rest.starts_with("<![CDATA[") {
            match rest.find("]]>") {
                Some(end) => {
                    rest = rest.get(end.saturating_add(3)..).unwrap_or_default();
                }
                None => {
                    diagnostics.push("unterminated CDATA section".to_owned());
                    break;
                }
            }
        } else if rest.starts_with("<?") {
            match rest.find("?>") {
                Some(end) => {
                    rest = rest.get(end.saturating_add(2)..).unwrap_or_default();
                }
                None => {
                    diagnostics.push("unterminated processing instruction".to_owned());
                    break;
                }
            }
        } else if rest.starts_with("<!") {
            match rest.get(2..).and_then(|tail| tail.find('>')) {
                Some(end) => {
                    rest = rest.get(end.saturating_add(3)..).unwrap_or_default();
                }
                None => {
                    diagnostics.push("unterminated declaration".to_owned());
                    break;
                }
            }
        } else if rest.starts_with("</") {
            let name_end = rest.get(2..).map_or(2, |tail| {
                2 + tail
                    .find(|c: char| {
                        !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'))
                    })
                    .unwrap_or(tail.len())
            });
            let name = rest
                .get(2..name_end)
                .unwrap_or_default()
                .to_ascii_lowercase();
            match rest.get(name_end..).and_then(|tail| tail.find('>')) {
                Some(tag_end) => {
                    let popped = stack.pop();
                    if popped.as_deref() != Some(name.as_str()) {
                        diagnostics.push(format!("unexpected closing tag </{name}>"));
                    }
                    rest = rest
                        .get(name_end.saturating_add(tag_end).saturating_add(1)..)
                        .unwrap_or_default();
                }
                None => {
                    diagnostics.push(format!("unterminated closing tag </{name}>"));
                    break;
                }
            }
        } else if rest.starts_with('<') {
            let name_end = rest.get(1..).map_or(1, |tail| {
                1 + tail
                    .find(|c: char| {
                        !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'))
                    })
                    .unwrap_or(tail.len())
            });
            let name = rest
                .get(1..name_end)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if name.is_empty() {
                diagnostics.push("malformed tag".to_owned());
                break;
            }
            // Find the closing `>` honoring quoted attribute values, and note a trailing `/`.
            let mut quote = 0_u8;
            let mut tag_end: Option<usize> = None;
            let mut self_closing = false;
            for (offset, byte) in rest.bytes().enumerate().skip(name_end) {
                if quote != 0 {
                    if byte == quote {
                        quote = 0;
                    }
                } else if byte == b'"' || byte == b'\'' {
                    quote = byte;
                } else if byte == b'>' {
                    let before = rest.get(..offset).unwrap_or_default().trim_end();
                    self_closing = before.ends_with('/');
                    tag_end = Some(offset);
                    break;
                }
            }
            let Some(tag_end) = tag_end else {
                diagnostics.push(format!("unterminated tag <{name}>"));
                break;
            };
            if stack.is_empty() {
                roots += 1;
                if roots == 1 && name != "svg" {
                    diagnostics.push(format!("root element is <{name}>, not <svg>"));
                }
                if roots > 1 {
                    diagnostics.push("more than one root element".to_owned());
                }
            }
            if !self_closing {
                stack.push(name);
            }
            rest = rest.get(tag_end.saturating_add(1)..).unwrap_or_default();
        } else {
            let text_end = rest.find('<').unwrap_or(rest.len());
            let text = rest.get(..text_end).unwrap_or_default();
            if stack.is_empty() && !text.trim().is_empty() {
                diagnostics.push("text outside the root element".to_owned());
            }
            rest = rest.get(text_end..).unwrap_or_default();
        }
        if diagnostics.len() >= MAX_DIAGNOSTICS {
            break;
        }
    }
    if let Some(unclosed) = stack.last() {
        diagnostics.push(format!("unclosed element <{unclosed}>"));
    }
    if roots == 0 {
        diagnostics.push("no root element".to_owned());
    }
    if body.trim().is_empty() {
        diagnostics.push("empty SVG".to_owned());
    }
    diagnostics
}

fn deck_diagnostics(body: &str) -> Vec<String> {
    match serde_json::from_str::<DeckDocument>(body) {
        Err(err) => vec![format!("invalid deck JSON: {err}")],
        Ok(deck) => match validate_deck(&deck) {
            Ok(()) => Vec::new(),
            Err(errors) => errors
                .iter()
                .map(|e| format!("{} {}: {}", e.field, e.code, e.message))
                .collect(),
        },
    }
}

type VersionStatusRow = (i32, Option<String>, Option<DateTime<Utc>>);

/// The current version for rows of `(version, stored status, checked at)`: the newest whose
/// effective status is not `invalid`, or the newest overall when every version is invalid.
pub(crate) fn current_version_for(rows: &[VersionStatusRow], now: DateTime<Utc>) -> Option<i32> {
    let mut sorted: Vec<&VersionStatusRow> = rows.iter().collect();
    sorted.sort_by_key(|row| std::cmp::Reverse(row.0));
    for row in &sorted {
        if effective_status(row.1.as_deref(), row.2, now) != "invalid" {
            return Some(row.0);
        }
    }
    sorted.first().map(|row| row.0)
}

/// Checks one stored body by kind, outside any transaction. React goes through the existing
/// sandbox build; an unavailable sandbox is `unchecked`, never the author's fault. Mermaid has
/// no parser available here without a new dependency (the sandbox bundle only embeds the
/// source), so it is recorded `unchecked` rather than guessed at.
pub(crate) async fn validate_body(
    state: &AppState,
    kind: &str,
    title: &str,
    body: &str,
    design_snapshot: Option<&Value>,
) -> ValidationOutcome {
    match kind {
        "react" => {
            if body.trim().is_empty() {
                return outcome("invalid", vec!["empty React source".to_owned()], body);
            }
            if !has_mountable_react_export(body) {
                return outcome(
                    "invalid",
                    vec![
                        "no_mountable_export: export a default component or a component named App"
                            .to_owned(),
                    ],
                    body,
                );
            }
            let palette = agents_sandbox::ResolvedDesignPalette::from_snapshot(design_snapshot);
            match state
                .sandbox
                .build_react_preview_with_palette(body, title, &palette)
                .await
            {
                Ok(_) => outcome("ok", Vec::new(), body),
                Err(SandboxExecError::BuildFailed(message)) => {
                    outcome("invalid", vec![message], body)
                }
                Err(_) => outcome(
                    "unchecked",
                    vec!["could not be checked: the sandbox build was unavailable".to_owned()],
                    body,
                ),
            }
        }
        "html" => {
            if body.trim().is_empty() {
                outcome("invalid", vec!["empty HTML".to_owned()], body)
            } else {
                outcome("ok", Vec::new(), body)
            }
        }
        "svg" => {
            let diagnostics = svg_diagnostics(body);
            if diagnostics.is_empty() {
                outcome("ok", Vec::new(), body)
            } else {
                outcome("invalid", diagnostics, body)
            }
        }
        "deck" => {
            let diagnostics = deck_diagnostics(body);
            if diagnostics.is_empty() {
                outcome("ok", Vec::new(), body)
            } else {
                outcome("invalid", diagnostics, body)
            }
        }
        "mermaid" => {
            if body.trim().is_empty() {
                outcome("invalid", vec!["empty Mermaid diagram".to_owned()], body)
            } else {
                outcome(
                    "unchecked",
                    vec![
                        "Mermaid syntax was not checked: no parser is available without a new dependency"
                            .to_owned(),
                    ],
                    body,
                )
            }
        }
        _ => outcome(
            "unchecked",
            vec![format!("{kind} sources are not checked")],
            body,
        ),
    }
}

async fn recompute_current(
    tx: &mut TenantTx<'_>,
    tenant: Uuid,
    prism_id: Uuid,
    force_current: Option<i32>,
    now: DateTime<Utc>,
) -> Result<Option<i32>, ApiError> {
    let rows: Vec<VersionStatusRow> = sqlx::query_as(
        "SELECT version, validation_status, validation_checked_at FROM prism_versions \
         WHERE tenant_id = $1 AND prism_id = $2 ORDER BY version DESC",
    )
    .bind(tenant)
    .bind(prism_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
    let current = force_current.or_else(|| current_version_for(&rows, now));
    sqlx::query("UPDATE prisms SET current_version = $1 WHERE tenant_id = $2 AND id = $3")
        .bind(current)
        .bind(tenant)
        .bind(prism_id)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
    Ok(current)
}

async fn read_view(
    tx: &mut TenantTx<'_>,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
    now: DateTime<Utc>,
) -> Result<VersionValidation, ApiError> {
    type ViewRow = (
        Option<String>,
        Option<String>,
        Option<DateTime<Utc>>,
        Option<String>,
        Option<i32>,
    );
    let row: Option<ViewRow> = sqlx::query_as(
        "SELECT v.validation_status, v.validation_diagnostics, v.validation_checked_at, \
                v.repair_status, p.current_version \
         FROM prism_versions v JOIN prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id \
         WHERE v.tenant_id = $1 AND v.prism_id = $2 AND v.version = $3",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
    let Some((status, diagnostics, checked_at, repair_status, current_version)) = row else {
        return Err(ApiError::new(agents_kernel::ErrorCode::NotFound));
    };
    Ok(VersionValidation {
        validation_status: effective_status(status.as_deref(), checked_at, now).to_owned(),
        validation_diagnostics: parse_diagnostics(diagnostics.as_deref()),
        repair_status,
        current_version,
    })
}

/// Validates one stored version and records the outcome. The version is claimed as `checking`
/// in a short transaction (concurrent callers see the claim and do not check twice), the check
/// itself runs with no transaction open, and the result plus the Prism's current version land
/// in a second short transaction. `force_current` is a person's own Studio save: it becomes
/// current even when invalid, with the diagnostics still recorded.
pub(crate) async fn validate_and_store(
    state: &AppState,
    principal: &Principal,
    prism_id: Uuid,
    version: i32,
    force_current: bool,
    occurrence: Option<&OccurrenceKey>,
) -> Result<VersionValidation, ApiError> {
    let tenant = principal.tenant_id.as_uuid();
    let now = Utc::now();
    let (kind, title, body, design_snapshot) = {
        let mut tx = tenant_tx(state, principal).await?;
        let row: Option<(String, String, String, Option<Value>)> = sqlx::query_as(
            "SELECT p.kind, p.title, COALESCE(v.body_content, ''), v.design_snapshot_json \
             FROM prism_versions v JOIN prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id \
             WHERE v.tenant_id = $1 AND v.prism_id = $2 AND v.version = $3 AND p.deleted_at IS NULL",
        )
        .bind(tenant)
        .bind(prism_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
        let Some(row) = row else {
            return Err(ApiError::new(agents_kernel::ErrorCode::NotFound));
        };
        let claimed = sqlx::query(
            "UPDATE prism_versions SET validation_status = 'checking', validation_checked_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 \
               AND (validation_status IS NULL OR validation_status = 'unchecked' \
                    OR (validation_status = 'checking' \
                        AND validation_checked_at < now() - interval '10 minutes'))",
        )
        .bind(tenant)
        .bind(prism_id)
        .bind(version)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
        if claimed.rows_affected() == 0 {
            // Already checked, or another caller holds the claim: report what is stored.
            let view = read_view(&mut tx, tenant, prism_id, version, now).await?;
            tx.commit()
                .await
                .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
            return Ok(view);
        }
        tx.commit()
            .await
            .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
        row
    };

    let checked = validate_body(state, &kind, &title, &body, design_snapshot.as_ref()).await;
    let diagnostics_json =
        serde_json::to_string(&checked.diagnostics).unwrap_or_else(|_| "[]".to_owned());

    let mut tx = tenant_tx(state, principal).await?;
    sqlx::query(
        "UPDATE prism_versions SET validation_status = $4, validation_diagnostics = $5, \
            validation_checked_at = now(), \
            repair_status = CASE WHEN $4 = 'ok' AND repair_status IS NULL THEN 'first_pass' \
                                 ELSE repair_status END \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .bind(checked.status)
    .bind(&diagnostics_json)
    .execute(tx.conn())
    .await
    .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
    if checked.status == "ok"
        && let Some(occ) = occurrence
    {
        sqlx::query(
            "UPDATE chat_prism_occurrences SET repair_status = 'first_pass' \
             WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = $4 \
               AND repair_status IS NULL",
        )
        .bind(tenant)
        .bind(occ.chat_id)
        .bind(&occ.message_id)
        .bind(occ.ordinal)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
    }
    let force = force_current.then_some(version);
    recompute_current(&mut tx, tenant, prism_id, force, Utc::now()).await?;
    let view = read_view(&mut tx, tenant, prism_id, version, now).await?;
    let mut view = view;
    if checked.status == "ok" && view.repair_status.is_none() {
        view.repair_status = Some("first_pass".to_owned());
    }
    tx.commit()
        .await
        .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-14T08:00:00Z")
            .unwrap_or_default()
            .with_timezone(&Utc)
    }

    #[test]
    fn a_well_formed_svg_with_one_root_passes() {
        assert!(
            svg_diagnostics("<svg viewBox=\"0 0 10 10\"><rect width=\"10\"/></svg>").is_empty()
        );
        assert!(
            svg_diagnostics(
                "<?xml version=\"1.0\"?>\n<svg><text>hi</text><path d=\"M0 0\"/></svg>"
            )
            .is_empty()
        );
    }

    #[test]
    fn an_owner_valid_svg_is_not_the_only_acceptance() {
        // A second root and an unclosed element are both refused.
        assert!(!svg_diagnostics("<svg></svg><svg></svg>").is_empty());
        assert!(!svg_diagnostics("<svg><g></svg>").is_empty());
        assert!(!svg_diagnostics("<div></div>").is_empty());
        assert!(!svg_diagnostics("hello <svg></svg>").is_empty());
        assert!(!svg_diagnostics("").is_empty());
    }

    #[test]
    fn stale_checking_reads_as_unchecked_and_old_rows_too() {
        let at = now();
        assert_eq!(effective_status(None, None, at), "unchecked");
        assert_eq!(effective_status(Some("checking"), Some(at), at), "checking");
        let later = at + TimeDelta::minutes(11);
        assert_eq!(
            effective_status(Some("checking"), Some(at), later),
            "unchecked"
        );
        assert_eq!(effective_status(Some("ok"), Some(at), later), "ok");
        assert_eq!(effective_status(Some("bogus"), None, at), "unchecked");
    }

    #[test]
    fn current_version_skips_invalid_but_falls_back_to_the_newest() {
        let at = now();
        let rows: Vec<VersionStatusRow> = vec![
            (1, Some("ok".into()), Some(at)),
            (2, Some("invalid".into()), Some(at)),
            (3, Some("invalid".into()), Some(at)),
        ];
        assert_eq!(current_version_for(&rows, at), Some(1));
        let all_bad: Vec<VersionStatusRow> = rows.iter().skip(1).cloned().collect();
        assert_eq!(current_version_for(&all_bad, at), Some(3));
        // An old, unchecked row is not invalid: it stays current.
        let with_old: Vec<VersionStatusRow> =
            vec![(2, Some("invalid".into()), Some(at)), (1, None, None)];
        assert_eq!(current_version_for(&with_old, at), Some(1));
        assert_eq!(current_version_for(&[], at), None);
    }

    #[test]
    fn mask_placeholders_are_recognised() {
        assert!(looks_masked("<p>call [PHONE] now</p>"));
        assert!(!looks_masked("<p>[not a mask]</p>"));
        assert!(!looks_masked("<p>plain</p>"));
    }

    #[tokio::test]
    async fn a_masked_failure_says_masked_in_its_diagnostics() {
        let state = AppState::default();
        let checked = validate_body(&state, "svg", "T", "<svg><text>[EMAIL]</text>", None).await;
        assert_eq!(checked.status, "invalid");
        assert!(
            checked.diagnostics.iter().any(|d| d.contains("masked")),
            "{:?}",
            checked.diagnostics
        );
        // The owner succeeds: the same shape without the mask or the breakage is ok.
        let valid = validate_body(&state, "svg", "T", "<svg><text>hi</text></svg>", None).await;
        assert_eq!(valid.status, "ok");
    }

    #[tokio::test]
    async fn mermaid_is_unchecked_not_guessed() {
        let state = AppState::default();
        let checked = validate_body(&state, "mermaid", "T", "flowchart TD\n A-->B", None).await;
        assert_eq!(checked.status, "unchecked");
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|d| d.contains("not checked")),
            "{:?}",
            checked.diagnostics
        );
    }

    #[tokio::test]
    async fn a_react_app_without_a_mountable_export_is_invalid() {
        let state = AppState::default();
        let checked = validate_body(
            &state,
            "react",
            "T",
            "export function helper() { return null; }",
            None,
        )
        .await;
        assert_eq!(checked.status, "invalid");
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|d| d.contains("no_mountable_export")),
            "{:?}",
            checked.diagnostics
        );
    }
}
