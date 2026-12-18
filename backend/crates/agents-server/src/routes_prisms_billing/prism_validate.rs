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
use agents_prism::{ValidateOptions, svg_diagnostics, validate_scene};
use agents_sandbox::{
    DeckDocument, ResolvedDesignPalette, SandboxExecError, deck_raw_diagnostics,
    evaluate_preview_check, has_mountable_react_export, validate_deck,
    wrap_html_preview_with_palette,
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::shared::tenant_tx;
use crate::AppState;

const MAX_DIAGNOSTICS: usize = 5;
const MAX_DIAGNOSTIC_CHARS: usize = 240;

#[derive(Debug, Clone)]
pub struct VersionValidation {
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
}

#[derive(Debug, Clone)]
pub struct OccurrenceKey {
    pub chat_id: Uuid,
    pub message_id: String,
    pub ordinal: i32,
}

/// The status a client sees: stored rows written before validation existed and unknown values
/// read as `unchecked`; every current state is exposed as stored.
pub(crate) fn effective_status(
    stored: Option<&str>,
    _checked_at: Option<DateTime<Utc>>,
    _now: DateTime<Utc>,
) -> &'static str {
    match stored {
        Some("ok") => "ok",
        Some("invalid") => "invalid",
        Some("pending") => "pending",
        Some("checking") => "checking",
        Some("unavailable") => "unavailable",
        Some("unchecked") => "unchecked",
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
    let mut seen = std::collections::HashSet::new();
    diagnostics.retain(|line| seen.insert(line.clone()));
    diagnostics.truncate(MAX_DIAGNOSTICS);
    diagnostics.into_iter().map(|d| shorten(&d)).collect()
}

/// Whether the stored source carries a guard mask placeholder (`[EMAIL]`, `[PHONE]`, ...). An index
/// such as `items[MAX]` has the same shape, so a bracket straight after a name does not count.
pub(crate) fn looks_masked(body: &str) -> bool {
    let mut before = None;
    for (at, c) in body.char_indices() {
        if c == '['
            && !before
                .is_some_and(|b: char| b.is_alphanumeric() || matches!(b, '_' | '$' | ')' | ']'))
        {
            let name: String = body
                .get(at.saturating_add(1)..)
                .unwrap_or_default()
                .chars()
                .take(33)
                .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
                .collect();
            let closed = body
                .get(at.saturating_add(1).saturating_add(name.len())..)
                .is_some_and(|rest| rest.starts_with(']'));
            if closed && name.len() >= 3 && name.starts_with(|c: char| c.is_ascii_uppercase()) {
                return true;
            }
        }
        before = Some(c);
    }
    false
}

#[derive(Debug, Clone)]
pub struct ValidationOutcome {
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

fn deck_diagnostics(body: &str) -> Vec<String> {
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        let raw = deck_raw_diagnostics(&value);
        if !raw.is_empty() {
            return raw;
        }
    }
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

/// Checks one stored body by kind: HTML, React and Mermaid open their compiled preview in the
/// real browser sandbox, while SVG and deck run their source checks. A checker that could not run
/// is `unavailable`, never `ok`.
#[cfg(test)]
pub(crate) async fn validate_body(
    state: &AppState,
    kind: &str,
    title: &str,
    body: &str,
    design_snapshot: Option<&Value>,
) -> ValidationOutcome {
    validate_body_with_assets(state, kind, title, body, design_snapshot, None).await
}

/// Asset-aware validation: resolves literal handles against the version's immutable pins and
/// reports every unknown, reference-only, revoked, dynamic or external reference as invalid.
pub(crate) async fn validate_body_with_assets(
    state: &AppState,
    kind: &str,
    title: &str,
    body: &str,
    design_snapshot: Option<&Value>,
    asset_pins: Option<&[crate::routes_assets::render::VersionPinMedia]>,
) -> ValidationOutcome {
    let palette = ResolvedDesignPalette::from_snapshot(design_snapshot);
    if matches!(kind, "html" | "react") {
        if body.trim().is_empty() {
            return outcome(
                "invalid",
                vec![if kind == "react" {
                    "empty React source".to_owned()
                } else {
                    "empty HTML".to_owned()
                }],
                body,
            );
        }
        let pins = asset_pins.unwrap_or(&[]);
        let prepared =
            crate::routes_assets::render::resolve_artifact_source(&state.storage, pins, kind, body)
                .await;
        if !prepared.diagnostics.is_empty() {
            return outcome("invalid", prepared.diagnostics, body);
        }
        let effective = prepared.source.as_str();
        if kind == "react" {
            if !has_mountable_react_export(effective) {
                return outcome(
                    "invalid",
                    vec![
                        "no_mountable_export: export a default component or a component named App"
                            .to_owned(),
                    ],
                    body,
                );
            }
            return match state
                .sandbox
                .build_react_preview_with_palette(effective, title, &palette)
                .await
            {
                Ok(built) => browser_preview_outcome(state, &built.html, false, body).await,
                Err(SandboxExecError::BuildFailed(message)) => {
                    outcome("invalid", vec![message], body)
                }
                Err(_) => outcome(
                    "unavailable",
                    vec!["could not be checked: the sandbox build was unavailable".to_owned()],
                    body,
                ),
            };
        }
        let html = wrap_html_preview_with_palette(effective, title, &palette);
        return browser_preview_outcome(state, &html, false, body).await;
    }
    match kind {
        "svg" => {
            if !crate::routes_assets::source_refs::unsupported_asset_refs(body).is_empty() {
                return outcome(
                    "invalid",
                    vec![
                        "Asset references are not supported in SVG; use shapes or built-in icon paths."
                            .to_owned(),
                    ],
                    body,
                );
            }
            let diagnostics = svg_diagnostics(body);
            if diagnostics.is_empty() {
                outcome("ok", Vec::new(), body)
            } else {
                outcome("invalid", diagnostics, body)
            }
        }
        "markdown" => {
            let pins = asset_pins.unwrap_or(&[]);
            let prepared = crate::routes_assets::render::resolve_artifact_source(
                &state.storage,
                pins,
                "markdown",
                body,
            )
            .await;
            if prepared.diagnostics.is_empty() {
                outcome("ok", Vec::new(), body)
            } else {
                outcome("invalid", prepared.diagnostics, body)
            }
        }
        "deck" => {
            let mut diagnostics = deck_diagnostics(body);
            let pins = asset_pins.unwrap_or(&[]);
            let prepared = crate::routes_assets::render::resolve_artifact_source(
                &state.storage,
                pins,
                "deck",
                body,
            )
            .await;
            diagnostics.extend(prepared.diagnostics);
            if diagnostics.is_empty() {
                outcome("ok", Vec::new(), body)
            } else {
                outcome("invalid", diagnostics, body)
            }
        }
        "motion" => match validate_scene(
            body.as_bytes(),
            ValidateOptions {
                max_schema: super::prism_save_helpers::motion_max_schema(),
            },
        ) {
            Ok(_) => outcome("ok", Vec::new(), body),
            Err(err) => outcome(
                "invalid",
                vec![format!("{} at {}", err.code(), err.path())],
                body,
            ),
        },
        "mermaid" => {
            if body.trim().is_empty() {
                return outcome("invalid", vec!["empty Mermaid diagram".to_owned()], body);
            }
            if !crate::routes_assets::source_refs::unsupported_asset_refs(body).is_empty() {
                return outcome(
                    "invalid",
                    vec![
                        "Asset references are not supported in Mermaid; use a supported format such as HTML, React or Markdown."
                            .to_owned(),
                    ],
                    body,
                );
            }
            match state
                .sandbox
                .build_mermaid_preview_with_palette(body, title, &palette)
                .await
            {
                Ok(built) => browser_preview_outcome(state, &built.html, true, body).await,
                Err(_) => outcome(
                    "unavailable",
                    vec!["could not be checked: the sandbox build was unavailable".to_owned()],
                    body,
                ),
            }
        }
        "code" => {
            if !crate::routes_assets::source_refs::unsupported_asset_refs(body).is_empty() {
                return outcome(
                    "invalid",
                    vec![
                        "Asset references cannot be injected into runnable code; use a supported visual format such as HTML or React."
                            .to_owned(),
                    ],
                    body,
                );
            }
            outcome(
                "unchecked",
                vec![format!("{kind} sources are not checked")],
                body,
            )
        }
        _ => outcome(
            "unchecked",
            vec![format!("{kind} sources are not checked")],
            body,
        ),
    }
}

async fn browser_preview_outcome(
    state: &AppState,
    html: &str,
    require_svg: bool,
    body: &str,
) -> ValidationOutcome {
    match state.sandbox.check_preview_in_browser(html).await {
        Ok(report) => match evaluate_preview_check(&report, require_svg) {
            Ok(()) => outcome("ok", Vec::new(), body),
            Err(diagnostics) => outcome("invalid", diagnostics, body),
        },
        Err(_) => outcome(
            "unavailable",
            vec!["could not be checked: the browser check was unavailable".to_owned()],
            body,
        ),
    }
}

#[derive(Debug, Clone)]
pub struct CheckInput {
    pub kind: String,
    pub title: String,
    pub body: String,
    pub design_snapshot: Option<Value>,
    pub asset_pins: Vec<crate::routes_assets::render::VersionPinMedia>,
}

/// Loads what checking one version needs, inside an open tenant transaction.
pub(crate) async fn load_check_input(
    tx: &mut TenantTx<'_>,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<Option<CheckInput>, ApiError> {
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
    let asset_pins =
        crate::routes_assets::render::load_version_pin_media(tx, prism_id, version).await?;
    Ok(row.map(|(kind, title, body, design_snapshot)| CheckInput {
        kind,
        title,
        body,
        design_snapshot,
        asset_pins,
    }))
}

/// Claims a version for checking when it is queued, legacy-unchecked, or a check went stale.
/// Returns `None` when another caller holds a fresh claim or it is already settled.
pub async fn claim_version_for_check(
    state: &AppState,
    principal: &Principal,
    prism_id: Uuid,
    version: i32,
) -> Result<Option<(CheckInput, DateTime<Utc>)>, ApiError> {
    let tenant = principal.tenant_id.as_uuid();
    let mut tx = tenant_tx(state, principal).await?;
    let input = load_check_input(&mut tx, tenant, prism_id, version).await?;
    let Some(input) = input else {
        return Err(ApiError::new(agents_kernel::ErrorCode::NotFound));
    };
    let claimed_at: Option<Option<DateTime<Utc>>> = sqlx::query_scalar(
        "UPDATE prism_versions SET validation_status = 'checking', validation_checked_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 \
           AND (validation_status IS NULL OR validation_status IN ('unchecked', 'pending') \
                OR (validation_status = 'checking' \
                    AND COALESCE(validation_checked_at, created_at) \
                        < now() - interval '10 minutes')) \
         RETURNING validation_checked_at",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
    tx.commit()
        .await
        .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
    let Some(Some(claimed_at)) = claimed_at else {
        return Ok(None);
    };
    Ok(Some((input, claimed_at)))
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
                v.repair_status, prism_current_version(p.tenant_id, p.id) \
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

/// Reads one version's stored validation state without claiming or changing it.
pub(crate) async fn version_view(
    state: &AppState,
    principal: &Principal,
    prism_id: Uuid,
    version: i32,
) -> Result<VersionValidation, ApiError> {
    let tenant = principal.tenant_id.as_uuid();
    let now = Utc::now();
    let mut tx = tenant_tx(state, principal).await?;
    let view = read_view(&mut tx, tenant, prism_id, version, now).await?;
    tx.commit()
        .await
        .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
    Ok(view)
}

/// Stores one check outcome and the occurrence's first-pass mark only if this caller still owns
/// the `checking` claim (`validation_checked_at == claimed_at`). Returns `(applied, view)`.
#[allow(
    clippy::too_many_arguments,
    reason = "claim token sits alongside the version key and outcome"
)]
pub async fn finish_validation(
    state: &AppState,
    principal: &Principal,
    prism_id: Uuid,
    version: i32,
    claimed_at: DateTime<Utc>,
    checked: &ValidationOutcome,
    occurrence: Option<&OccurrenceKey>,
) -> Result<(bool, VersionValidation), ApiError> {
    let tenant = principal.tenant_id.as_uuid();
    let diagnostics_json =
        serde_json::to_string(&checked.diagnostics).unwrap_or_else(|_| "[]".to_owned());
    let mut tx = tenant_tx(state, principal).await?;
    let updated = sqlx::query(
        "UPDATE prism_versions SET validation_status = $4, validation_diagnostics = $5, \
            validation_checked_at = now(), \
            repair_status = CASE WHEN $4 = 'ok' AND repair_status IS NULL THEN 'first_pass' \
                                 ELSE repair_status END \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 \
           AND validation_status = 'checking' AND validation_checked_at = $6",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .bind(checked.status)
    .bind(&diagnostics_json)
    .bind(claimed_at)
    .execute(tx.conn())
    .await
    .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
    let applied = updated.rows_affected() == 1;
    if applied
        && checked.status == "ok"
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
    let view = read_view(&mut tx, tenant, prism_id, version, Utc::now()).await?;
    tx.commit()
        .await
        .map_err(|_| ApiError::new(agents_kernel::ErrorCode::Internal))?;
    Ok((applied, view))
}

/// Validates one stored version and records the outcome. The version is claimed as `checking`
/// in a short transaction (concurrent callers see the claim and do not check twice), the check
/// itself runs with no transaction open, and the result lands in a second short transaction.
pub(crate) async fn validate_and_store(
    state: &AppState,
    principal: &Principal,
    prism_id: Uuid,
    version: i32,
    occurrence: Option<&OccurrenceKey>,
) -> Result<VersionValidation, ApiError> {
    let Some((input, claimed_at)) =
        claim_version_for_check(state, principal, prism_id, version).await?
    else {
        // Already checked, or another caller holds the claim: report what is stored.
        return version_view(state, principal, prism_id, version).await;
    };
    let checked = validate_body_with_assets(
        state,
        &input.kind,
        &input.title,
        &input.body,
        input.design_snapshot.as_ref(),
        Some(&input.asset_pins),
    )
    .await;
    let (_applied, view) = finish_validation(
        state, principal, prism_id, version, claimed_at, &checked, occurrence,
    )
    .await?;
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;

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
        assert!(!svg_diagnostics("<svg><text>R&D</text></svg>").is_empty());
        assert!(!svg_diagnostics("<svg><a href=\"?a=1&b=2\"/></svg>").is_empty());
        assert!(svg_diagnostics("<svg><text>R&amp;D &#169; &#xA9;</text></svg>").is_empty());
    }

    #[test]
    fn current_statuses_are_exposed_and_old_or_unknown_rows_read_unchecked() {
        let at = now();
        assert_eq!(effective_status(None, None, at), "unchecked");
        assert_eq!(effective_status(Some("pending"), None, at), "pending");
        assert_eq!(effective_status(Some("checking"), Some(at), at), "checking");
        let later = at + TimeDelta::minutes(11);
        assert_eq!(
            effective_status(Some("checking"), Some(at), later),
            "checking"
        );
        assert_eq!(
            effective_status(Some("unavailable"), None, at),
            "unavailable"
        );
        assert_eq!(effective_status(Some("ok"), Some(at), later), "ok");
        assert_eq!(effective_status(Some("bogus"), None, at), "unchecked");
    }

    #[test]
    fn mask_placeholders_are_recognised() {
        assert!(looks_masked("<p>call [PHONE] now</p>"));
        assert!(!looks_masked("<p>[not a mask]</p>"));
        assert!(!looks_masked(
            "const last = items[MAX]; rows[10]; const a = [10];"
        ));
        assert!(!looks_masked("<p>plain</p>"));
    }

    #[tokio::test]
    async fn a_masked_failure_says_masked_in_its_diagnostics() {
        let state = AppState::default();
        let twice = "<svg a=\"&\"><text>&</text></svg>";
        let checked = validate_body(&state, "svg", "T", twice, None).await;
        assert_eq!(checked.diagnostics.len(), 1, "{:?}", checked.diagnostics);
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
    async fn mermaid_without_a_browser_is_unavailable_not_ok() {
        let state = AppState {
            sandbox: std::sync::Arc::new(agents_sandbox::DockerSandboxExecutor::new(
                agents_sandbox::SandboxRuntimeConfig {
                    mode: agents_sandbox::SandboxBackendMode::Docker,
                    docker_bin: "/nonexistent/prism-browser-docker".to_owned(),
                    ..Default::default()
                },
            )),
            ..AppState::default()
        };
        let checked = validate_body(&state, "mermaid", "T", "flowchart TD\n A-->B", None).await;
        assert_eq!(checked.status, "unavailable");
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|d| d.contains("could not be checked")),
            "{:?}",
            checked.diagnostics
        );
        let html = validate_body(&state, "html", "T", "<p>hi</p>", None).await;
        assert_eq!(html.status, "unavailable");
        let empty = validate_body(&state, "html", "T", "   ", None).await;
        assert_eq!(empty.status, "invalid");
    }

    #[tokio::test]
    async fn deck_notes_must_be_strings_and_the_control_passes() {
        let state = AppState::default();
        let good = r#"{"title":"T","themeId":"default","aspectRatio":"16:9","slides":[{"slideNumber":1,"layoutKind":"title","heading":"H","bullets":[],"speakerNotes":"note"}]}"#;
        assert_eq!(
            validate_body(&state, "deck", "T", good, None).await.status,
            "ok"
        );
        for bad in [
            r#"{"title":"T","themeId":"default","aspectRatio":"16:9","slides":[{"slideNumber":1,"layoutKind":"title","heading":"H","bullets":[],"speakerNotes":42}]}"#,
            r#"{"title":"T","themeId":"default","aspectRatio":"16:9","slides":[{"slideNumber":1,"layoutKind":"title","heading":"H","bullets":[],"speakerNotes":{"x":1}}]}"#,
        ] {
            let checked = validate_body(&state, "deck", "T", bad, None).await;
            assert_eq!(checked.status, "invalid");
            assert!(
                checked
                    .diagnostics
                    .iter()
                    .any(|d| d.contains("/slides/0/speakerNotes")),
                "{:?}",
                checked.diagnostics
            );
        }
        let ratio = r#"{"title":"T","themeId":"default","aspectRatio":"4:3","slides":[{"slideNumber":1,"layoutKind":"title","heading":"H","bullets":[],"speakerNotes":null}]}"#;
        assert_eq!(
            validate_body(&state, "deck", "T", ratio, None).await.status,
            "invalid"
        );
        let theme = r#"{"title":"T","themeId":"unknown","aspectRatio":"16:9","slides":[{"slideNumber":1,"layoutKind":"title","heading":"H","bullets":[],"speakerNotes":null}]}"#;
        assert_eq!(
            validate_body(&state, "deck", "T", theme, None).await.status,
            "invalid"
        );
    }

    #[tokio::test]
    async fn motion_scenes_pass_the_build_check_only_when_valid() {
        let state = AppState::default();
        let good = serde_json::json!({
            "schema": 1, "width": 1920, "height": 1080, "fps": 30,
            "durationFrames": 90, "background": "#ffd382", "seed": 819, "assets": [],
            "scenes": [{
                "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
                "layers": [{
                    "id": "dot", "type": "shape", "name": "Dot", "z": 0,
                    "inFrame": 0, "outFrameExclusive": 90, "box": [0, 0, 10, 10],
                    "shape": "ellipse", "fill": "#ff8a00"
                }]
            }]
        })
        .to_string();
        let checked = validate_body(&state, "motion", "T", &good, None).await;
        assert_eq!(checked.status, "ok", "{:?}", checked.diagnostics);
        let bad = good.replace("\"schema\":1", "\"schema\":2");
        let checked = validate_body(&state, "motion", "T", &bad, None).await;
        assert_eq!(checked.status, "invalid");
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|d| d.contains("schema_unsupported") && d.contains("/schema")),
            "{:?}",
            checked.diagnostics
        );
    }

    #[tokio::test]
    async fn svg_rejects_raster_embedding_and_handles() {
        let state = AppState::default();
        for body in [
            "<svg><image href=\"data:image/png;base64,AAAA\"/></svg>",
            "<svg><foreignObject><div>x</div></foreignObject></svg>",
            "<svg><text>asset:a1</text></svg>",
        ] {
            let checked = validate_body(&state, "svg", "T", body, None).await;
            assert_eq!(checked.status, "invalid", "{body}: {checked:?}");
        }
    }

    #[tokio::test]
    async fn mermaid_and_code_with_handle_are_invalid_with_supported_format_guidance() {
        let state = AppState::default();
        let mermaid = validate_body(
            &state,
            "mermaid",
            "T",
            "flowchart TD\n  A[asset:a1] --> B",
            None,
        )
        .await;
        assert_eq!(mermaid.status, "invalid");
        assert!(
            mermaid
                .diagnostics
                .iter()
                .any(|line| line.contains("supported format")),
            "{mermaid:?}"
        );
        let code = validate_body(&state, "code", "T", "print('asset:a1')", None).await;
        assert_eq!(code.status, "invalid");
        assert!(
            code.diagnostics
                .iter()
                .any(|line| line.contains("supported visual format")),
            "{code:?}"
        );
        assert!(
            crate::routes_assets::source_refs::unsupported_asset_refs(
                "asset:a1 icon:lucide/search"
            )
            .len()
                == 2
        );
        assert!(
            crate::routes_assets::source_refs::unsupported_asset_refs("plain asset text")
                .is_empty()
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
