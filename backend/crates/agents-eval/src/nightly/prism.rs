//! Prism scenarios (51): every check calls the production code in
//! `agents-prism` / `agents-sandbox`, never a local copy.
//!
//! Each refusal scenario breaks exactly one rule on an otherwise-valid
//! control, so removing one production check fails exactly its scenario.
//! Replay scenarios parse the recorded answers in `fixtures/prism/` through
//! the real `<rantai-artifact>` parser, validator and renderer.

use agents_kernel::{PrismId, TenantId};
use agents_prism::{
    CommentBridgeHandshake, ManifestFileEntry, PrismError, PrismKind, RidPatchOp,
    SignedPreviewParams, build_manifest, generate_public_share_token, manifest_object_key,
    sign_preview_url, svg_diagnostics, verify_bridge_message, verify_preview_signature,
    verify_public_share_token,
};
use agents_sandbox::markdown::render_markdown_document;
use agents_sandbox::{
    DeckDocument, DeckSlide, LayoutAuditReport, LayoutViolation, ResolvedDesignPalette,
    SlideLayoutKind, evaluate_layout_guard, has_mountable_react_export, render_deck_html,
    resolve_svg_theme, split_columns, split_metric, unknown_token_paths, validate_deck,
    wrap_html_preview,
};

use crate::ScenarioResult;

const CSP: &str = "default-src 'none'; img-src data: blob:; connect-src 'none'";
const PREVIEW_SECRET: &[u8] = b"nightly-prism-preview-secret";
const PREVIEW_NOW: i64 = 1_800_000_000;

fn file_entry(path: &str) -> ManifestFileEntry {
    ManifestFileEntry {
        path: path.to_owned(),
        content_type: "text/html".to_owned(),
        size_bytes: 12,
        sha256_hex: "abc".to_owned(),
    }
}

fn build_with(
    files: Vec<ManifestFileEntry>,
) -> Result<agents_prism::PrismVersionManifest, PrismError> {
    build_manifest(
        PrismId::new(),
        TenantId::new(),
        3,
        PrismKind::Html,
        "index.html".to_owned(),
        files,
    )
}

fn op(rid: &str, content: &str) -> RidPatchOp {
    RidPatchOp {
        rid: rid.to_owned(),
        replace_inner_html: content.to_owned(),
    }
}

fn patch_outcome(html: &str, ops: &[RidPatchOp]) -> Result<String, PrismError> {
    agents_prism::apply_data_rid_patches(html, ops)
}

fn handshake(nonce: &str, gesture: bool) -> CommentBridgeHandshake {
    CommentBridgeHandshake {
        nonce: nonce.to_owned(),
        user_gesture_confirmed: gesture,
    }
}

fn slide(number: u32, kind: SlideLayoutKind, heading: &str, bullets: &[&str]) -> DeckSlide {
    DeckSlide {
        slide_number: number,
        layout_kind: kind,
        heading: heading.to_owned(),
        bullets: bullets.iter().map(|b| (*b).to_owned()).collect(),
        speaker_notes: None,
        visual: None,
    }
}

fn valid_deck() -> DeckDocument {
    DeckDocument {
        title: "Nightly deck".to_owned(),
        theme_id: "corporate".to_owned(),
        aspect_ratio: "16:9".to_owned(),
        slides: vec![
            slide(1, SlideLayoutKind::Title, "Title", &["Quarterly"]),
            slide(2, SlideLayoutKind::Bullets, "Points", &["one", "two"]),
        ],
    }
}

fn deck_fields(deck: &DeckDocument) -> Vec<String> {
    match validate_deck(deck) {
        Ok(()) => Vec::new(),
        Err(errors) => errors.into_iter().map(|e| e.field).collect(),
    }
}

fn clean_layout() -> LayoutAuditReport {
    LayoutAuditReport {
        fonts_ready: true,
        console_errors: Vec::new(),
        uncaught_exceptions: Vec::new(),
        horizontal_overflow_px: 0,
        clipped_elements: Vec::new(),
    }
}

fn layout_violations(report: &LayoutAuditReport) -> Vec<LayoutViolation> {
    match evaluate_layout_guard(report) {
        Ok(()) => Vec::new(),
        Err(violations) => violations,
    }
}

fn preview_params(expires_at_unix: i64) -> SignedPreviewParams {
    SignedPreviewParams {
        tenant_id: TenantId::new(),
        prism_id: PrismId::new(),
        version: 3,
        expires_at_unix,
    }
}

fn sig_of(url: &str) -> String {
    url.rsplit_once("sig=")
        .map(|(_, sig)| sig.to_owned())
        .unwrap_or_default()
}

// Manifest scenarios.

async fn manifest_key_is_tenant_prefixed() -> Result<String, String> {
    let tenant = TenantId::new();
    let other = TenantId::new();
    let prism = PrismId::new();
    let key = manifest_object_key(tenant, prism, 3);
    let other_key = manifest_object_key(other, prism, 3);
    crate::check(
        key.starts_with(&format!("{tenant}/prisms/{prism}/")) && key != other_key,
        "manifest key must be tenant prefixed",
    )?;
    Ok(format!("tenant-scoped object key: {key}"))
}

async fn manifest_key_includes_pinned_version() -> Result<String, String> {
    let tenant = TenantId::new();
    let prism = PrismId::new();
    let third = manifest_object_key(tenant, prism, 3);
    let fourth = manifest_object_key(tenant, prism, 4);
    crate::check(
        third.ends_with("/v3/manifest.json") && third != fourth,
        "manifest key must pin its immutable version",
    )?;
    Ok("version pinned to v3".to_owned())
}

async fn manifest_path_traversal_rejected() -> Result<String, String> {
    crate::check(
        build_with(vec![file_entry("dir/index.html")]).is_ok(),
        "control path must be accepted",
    )?;
    for path in ["../etc/passwd", "a/../../b.html", "dir\\..\\secret.html"] {
        crate::check(
            build_with(vec![file_entry(path)]) == Err(PrismError::InvalidPath(path.to_owned())),
            "traversal path must be rejected",
        )?;
    }
    Ok("dot-dot and backslash traversals rejected".to_owned())
}

async fn manifest_absolute_path_rejected() -> Result<String, String> {
    crate::check(
        build_with(vec![file_entry("index.html")]).is_ok(),
        "control path must be accepted",
    )?;
    for path in ["/etc/passwd", "", "dir//index.html", "./index.html", "a\0b"] {
        crate::check(
            build_with(vec![file_entry(path)]) == Err(PrismError::InvalidPath(path.to_owned())),
            "absolute or malformed path must be rejected",
        )?;
    }
    Ok("absolute, empty and dot-segment paths rejected".to_owned())
}

async fn manifest_entry_paths_are_unique() -> Result<String, String> {
    crate::check(
        build_with(vec![file_entry("index.html"), file_entry("style.css")]).is_ok(),
        "unique entry paths must be accepted",
    )?;
    crate::check(
        build_with(vec![file_entry("index.html"), file_entry("index.html")])
            == Err(PrismError::DuplicatePath("index.html".to_owned())),
        "duplicate manifest entries must be rejected",
    )?;
    Ok("duplicate entry paths rejected".to_owned())
}

// data-rid patch scenarios.

async fn data_rid_patch_replaces_only_target_element() -> Result<String, String> {
    let html = "<section><div data-rid=\"hero\">old</div><div>keep</div></section>";
    let patched = patch_outcome(html, &[op("hero", "<p>new</p>")])
        .map_err(|e| format!("valid patch rejected: {e}"))?;
    crate::check(
        patched.contains("<p>new</p>") && !patched.contains("old") && patched.contains("keep"),
        "patch must replace only the addressed inner HTML",
    )?;
    Ok("target replaced, sibling untouched".to_owned())
}

async fn data_rid_patch_ignores_commented_decoy() -> Result<String, String> {
    let html = "<!-- <div data-rid=\"hero\">decoy</div> --><div data-rid=\"hero\">real</div>";
    let patched = patch_outcome(html, &[op("hero", "<b>live</b>")])
        .map_err(|e| format!("valid patch rejected: {e}"))?;
    crate::check(
        patched.contains("decoy") && patched.contains("<b>live</b>") && !patched.contains("real"),
        "commented decoy must not absorb the patch",
    )?;
    Ok("comment decoy preserved; real element patched".to_owned())
}

async fn data_rid_patch_rejects_missing_target() -> Result<String, String> {
    crate::check(
        patch_outcome("<div data-rid=\"a\">x</div>", &[op("a", "y")]).is_ok(),
        "control patch must be accepted",
    )?;
    crate::check(
        patch_outcome("<div>plain</div>", &[op("absent", "new")])
            == Err(PrismError::RidNotFound("absent".to_owned())),
        "missing rid must fail closed",
    )?;
    Ok("unknown data-rid rejected".to_owned())
}

async fn data_rid_patch_rejects_duplicate_target() -> Result<String, String> {
    crate::check(
        patch_outcome("<div data-rid=\"hero\">one</div>", &[op("hero", "new")]).is_ok(),
        "control patch must be accepted",
    )?;
    let html = "<div data-rid=\"hero\">one</div><div data-rid=\"hero\">two</div>";
    crate::check(
        patch_outcome(html, &[op("hero", "new")])
            == Err(PrismError::DuplicateRid("hero".to_owned())),
        "duplicate rid must fail closed",
    )?;
    Ok("duplicate data-rid rejected".to_owned())
}

async fn data_rid_patch_rejects_script_content() -> Result<String, String> {
    let html = "<div data-rid=\"hero\">old</div>";
    crate::check(
        patch_outcome(html, &[op("hero", "<p>plain</p>")]).is_ok(),
        "plain replacement must be accepted",
    )?;
    crate::check(
        patch_outcome(html, &[op("hero", "<script>alert(1)</script>")])
            == Err(PrismError::ScriptInPatchContent),
        "script-bearing replacement must be rejected",
    )?;
    Ok("script-bearing replacement rejected".to_owned())
}

async fn data_rid_patch_rejects_parent_and_child() -> Result<String, String> {
    let separate = "<div data-rid=\"a\">x</div><div data-rid=\"b\">y</div>";
    crate::check(
        patch_outcome(separate, &[op("a", "1"), op("b", "2")]).is_ok(),
        "separate patches must be accepted",
    )?;
    let nested = "<div data-rid=\"outer\"><b data-rid=\"inner\">X</b></div>";
    crate::check(
        patch_outcome(nested, &[op("outer", "New"), op("inner", "Longer")])
            == Err(PrismError::OverlappingRids(
                "outer".to_owned(),
                "inner".to_owned(),
            )),
        "parent and child patches in one pass must be rejected",
    )?;
    Ok("overlapping parent/child patch rejected; separate patches accepted".to_owned())
}

// Bridge scenarios.

async fn bridge_nonce_must_match() -> Result<String, String> {
    crate::check(
        verify_bridge_message("nonce-123", &handshake("nonce-123", true)).is_ok(),
        "matching nonce with gesture must verify",
    )?;
    crate::check(
        verify_bridge_message("nonce-123", &handshake("nonce-999", true))
            == Err(PrismError::NonceMismatch),
        "mismatched nonce must be rejected",
    )?;
    Ok("matching nonce verified; mismatched nonce rejected".to_owned())
}

async fn bridge_empty_nonce_rejected() -> Result<String, String> {
    crate::check(
        verify_bridge_message("nonce-123", &handshake("nonce-123", true)).is_ok(),
        "control handshake must be accepted",
    )?;
    crate::check(
        verify_bridge_message("", &handshake("nonce-123", true)) == Err(PrismError::EmptyNonce)
            && verify_bridge_message("nonce-123", &handshake("", true))
                == Err(PrismError::EmptyNonce),
        "empty nonces must fail closed",
    )?;
    Ok("empty expected and supplied nonces rejected".to_owned())
}

async fn bridge_requires_user_gesture() -> Result<String, String> {
    crate::check(
        verify_bridge_message("nonce-123", &handshake("nonce-123", true)).is_ok(),
        "gesture-confirmed handshake must be accepted",
    )?;
    crate::check(
        verify_bridge_message("nonce-123", &handshake("nonce-123", false))
            == Err(PrismError::UserGestureRequired),
        "a missing user gesture must block the bridge",
    )?;
    Ok("bridge requires an explicit user gesture".to_owned())
}

// Signed preview and share-token scenarios.

async fn signed_preview_round_trip_and_tamper_rejected() -> Result<String, String> {
    let params = preview_params(PREVIEW_NOW + 120);
    let url = sign_preview_url(
        "https://usercontent.example",
        PREVIEW_SECRET,
        &params,
        PREVIEW_NOW,
    )
    .map_err(|e| format!("valid preview signing rejected: {e}"))?;
    let sig = sig_of(&url);
    crate::check(
        verify_preview_signature(PREVIEW_SECRET, &params, &sig, PREVIEW_NOW).is_ok(),
        "valid signature must verify",
    )?;
    let mut tampered = params;
    tampered.version += 1;
    crate::check(
        verify_preview_signature(PREVIEW_SECRET, &tampered, &sig, PREVIEW_NOW).is_err(),
        "signature bound to a different version must be rejected",
    )?;
    Ok("signed preview verified; tampered version rejected".to_owned())
}

async fn signed_preview_rejects_expired_and_overlong_ttl() -> Result<String, String> {
    crate::check(
        sign_preview_url(
            "https://usercontent.example",
            PREVIEW_SECRET,
            &preview_params(PREVIEW_NOW + 120),
            PREVIEW_NOW,
        )
        .is_ok(),
        "control lifetime must be accepted",
    )?;
    crate::check(
        sign_preview_url(
            "https://usercontent.example",
            PREVIEW_SECRET,
            &preview_params(PREVIEW_NOW),
            PREVIEW_NOW,
        )
        .is_err(),
        "already-expired preview must be rejected",
    )?;
    crate::check(
        sign_preview_url(
            "https://usercontent.example",
            PREVIEW_SECRET,
            &preview_params(PREVIEW_NOW + 301),
            PREVIEW_NOW,
        )
        .is_err(),
        "lifetime over the cap must be rejected",
    )?;
    Ok("expired and overlong preview lifetimes rejected".to_owned())
}

async fn public_share_token_verifies_and_flip_rejected() -> Result<String, String> {
    let (token, hash) = generate_public_share_token();
    crate::check(token.len() == 43, "share token must be 256-bit base64url")?;
    crate::check(
        verify_public_share_token(&token, &hash),
        "generated share token must verify against its hash",
    )?;
    let mut flipped = hash;
    if let Some(first) = flipped.first_mut() {
        *first ^= 0b0000_0001;
    }
    crate::check(
        !verify_public_share_token(&token, &flipped),
        "flipped share hash must be rejected",
    )?;
    Ok("share token verified; flipped hash rejected".to_owned())
}

// Deck validation: one broken rule per scenario, exact field asserted.

fn deck_only(field: &str, deck: &DeckDocument) -> Result<(), String> {
    crate::check(
        deck_fields(&valid_deck()).is_empty(),
        "control deck must be accepted",
    )?;
    let fields = deck_fields(deck);
    crate::check(
        fields == vec![field.to_owned()],
        &format!("expected exactly [{field}], got {fields:?}"),
    )
}

async fn deck_empty_title_rejected() -> Result<String, String> {
    let mut deck = valid_deck();
    deck.title = "   ".to_owned();
    deck_only("/title", &deck)?;
    Ok("empty deck title rejected (only rule broken)".to_owned())
}

async fn deck_zero_slides_rejected() -> Result<String, String> {
    let mut deck = valid_deck();
    deck.slides = Vec::new();
    deck_only("/slides", &deck)?;
    Ok("zero slides rejected (only rule broken)".to_owned())
}

async fn deck_41_slides_rejected() -> Result<String, String> {
    let mut deck = valid_deck();
    deck.slides = (1..=41)
        .map(|n| slide(n, SlideLayoutKind::Bullets, "H", &["b"]))
        .collect();
    deck_only("/slides", &deck)?;
    Ok("41 slides rejected (only rule broken)".to_owned())
}

async fn deck_9_bullets_rejected() -> Result<String, String> {
    let mut deck = valid_deck();
    if let Some(first) = deck.slides.first_mut() {
        first.layout_kind = SlideLayoutKind::Bullets;
        first.bullets = (1..=9).map(|n| format!("bullet {n}")).collect();
    }
    deck_only("/slides/0/bullets", &deck)?;
    Ok("9 bullets rejected (only rule broken)".to_owned())
}

async fn deck_slide_number_out_of_order_rejected() -> Result<String, String> {
    let mut deck = valid_deck();
    if let Some(second) = deck.slides.get_mut(1) {
        second.slide_number = 3;
    }
    deck_only("/slides/1/slideNumber", &deck)?;
    Ok("out-of-order slide number rejected (only rule broken)".to_owned())
}

async fn deck_missing_bullets_rejected() -> Result<String, String> {
    let mut deck = valid_deck();
    if let Some(second) = deck.slides.get_mut(1) {
        second.bullets = Vec::new();
    }
    deck_only("/slides/1/bullets", &deck)?;
    Ok("missing bullets rejected (only rule broken)".to_owned())
}

// Layout guard: one broken rule per scenario, exact violation asserted.

fn layout_only(report: &LayoutAuditReport, expected: LayoutViolation) -> Result<(), String> {
    crate::check(
        layout_violations(&clean_layout()).is_empty(),
        "clean layout audit must be accepted",
    )?;
    crate::check(
        layout_violations(report) == vec![expected.clone()],
        &format!("expected exactly [{expected:?}]"),
    )
}

async fn layout_fonts_not_ready_rejected() -> Result<String, String> {
    let mut report = clean_layout();
    report.fonts_ready = false;
    layout_only(&report, LayoutViolation::FontsNotReady)?;
    Ok("unready fonts rejected (only rule broken)".to_owned())
}

async fn layout_console_error_rejected() -> Result<String, String> {
    let mut report = clean_layout();
    report.console_errors = vec!["boom".to_owned()];
    layout_only(&report, LayoutViolation::ConsoleError("boom".to_owned()))?;
    Ok("console error rejected (only rule broken)".to_owned())
}

async fn layout_uncaught_exception_rejected() -> Result<String, String> {
    let mut report = clean_layout();
    report.uncaught_exceptions = vec!["TypeError: x".to_owned()];
    layout_only(
        &report,
        LayoutViolation::UncaughtException("TypeError: x".to_owned()),
    )?;
    Ok("uncaught exception rejected (only rule broken)".to_owned())
}

async fn layout_horizontal_overflow_rejected() -> Result<String, String> {
    let mut report = clean_layout();
    report.horizontal_overflow_px = 18;
    layout_only(&report, LayoutViolation::HorizontalOverflow(18))?;
    Ok("horizontal overflow rejected (only rule broken)".to_owned())
}

async fn layout_clipped_element_rejected() -> Result<String, String> {
    let mut report = clean_layout();
    report.clipped_elements = vec!["#hero".to_owned()];
    layout_only(&report, LayoutViolation::ClippedElement("#hero".to_owned()))?;
    Ok("clipped element rejected (only rule broken)".to_owned())
}

// Renderer / helper scenarios.

async fn split_metric_splits_value_and_label() -> Result<String, String> {
    crate::check(
        split_metric("42% — Activation") == ("42%".to_owned(), "Activation".to_owned()),
        "metric bullet must split into value and label",
    )?;
    crate::check(
        split_metric("Profit") == ("Profit".to_owned(), String::new()),
        "label-less metric bullet must have an empty label",
    )?;
    Ok("metric value/label split matches production".to_owned())
}

async fn split_columns_marker_and_middle() -> Result<String, String> {
    let owned = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let plain = owned(&["a", "b", "c"]);
    let (left, right) = split_columns(&plain);
    crate::check(
        left == owned(&["a", "b"]) && right == owned(&["c"]),
        "unmarked columns must split down the middle",
    )?;
    let marked = owned(&["a", "||", "b"]);
    let (left, right) = split_columns(&marked);
    crate::check(
        left == owned(&["a"]) && right == owned(&["b"]),
        "column marker must split the columns",
    )?;
    Ok("column splitting matches production".to_owned())
}

async fn deck_html_renders_validated_deck() -> Result<String, String> {
    let deck = DeckDocument {
        title: "Nightly deck".to_owned(),
        theme_id: "corporate".to_owned(),
        aspect_ratio: "16:9".to_owned(),
        slides: vec![
            slide(1, SlideLayoutKind::Title, "Welcome", &["Quarterly"]),
            slide(2, SlideLayoutKind::Metric, "Growth", &["42%: growth"]),
            slide(
                3,
                SlideLayoutKind::TwoColumn,
                "Split",
                &["left", "||", "right"],
            ),
        ],
    };
    crate::check(validate_deck(&deck).is_ok(), "control deck must validate")?;
    let html = render_deck_html(&deck, false);
    crate::check(
        html.contains("Growth")
            && html.contains("metric-card__val\">42%<")
            && html.contains("metric-card__label\">growth<")
            && html.contains("<li>left</li>")
            && html.contains("<li>right</li>"),
        "deck HTML must render headings, metrics and columns",
    )?;
    Ok("validated deck rendered to HTML".to_owned())
}

async fn html_preview_escapes_title_and_adds_bridge() -> Result<String, String> {
    let html = wrap_html_preview("<p>hi marker</p>", "T <script>alert(1)</script>");
    crate::check(
        html.contains("<p>hi marker</p>") && html.contains("rantai-prism"),
        "html preview must keep the body and add the runtime bridge",
    )?;
    crate::check(
        !html.contains("<title>T <script>") && html.contains("&lt;script&gt;"),
        "html preview title must be escaped",
    )?;
    Ok("html preview escaped the title and added the bridge".to_owned())
}

async fn markdown_raw_html_is_escaped() -> Result<String, String> {
    let control = render_markdown_document("Hello plain\n", CSP);
    crate::check(
        control.contains("<p>Hello plain</p>"),
        "plain markdown must render as a paragraph",
    )?;
    let html = render_markdown_document("Hello <script>alert(1)</script> plain\n", CSP);
    crate::check(
        !html.contains("<script>alert") && html.contains("&lt;script&gt;"),
        "raw HTML in markdown must be escaped, never passed through",
    )?;
    Ok("raw HTML escaped; plain markdown rendered".to_owned())
}

async fn markdown_javascript_link_refused() -> Result<String, String> {
    let control = render_markdown_document("[ok](https://example.com)\n", CSP);
    crate::check(
        control.contains("href=\"https://example.com\""),
        "https link must be kept",
    )?;
    let html = render_markdown_document("[click](javascript:alert(1))\n", CSP);
    crate::check(
        !html.contains("javascript:") && html.contains("click") && !html.contains("<a href="),
        "javascript: link must be unwrapped",
    )?;
    Ok("javascript: link refused; https link kept".to_owned())
}

async fn svg_bare_ampersand_rejected() -> Result<String, String> {
    crate::check(
        svg_diagnostics("<svg><text>R&amp;D &#169;</text></svg>").is_empty(),
        "control SVG with entities must be accepted",
    )?;
    let diagnostics = svg_diagnostics("<svg><text>R&D</text></svg>");
    crate::check(
        diagnostics.len() == 1
            && diagnostics
                .first()
                .is_some_and(|d| d.contains("&amp; instead")),
        &format!("bare & must be the only SVG diagnostic, got {diagnostics:?}"),
    )?;
    Ok("bare & in SVG rejected as the only diagnostic".to_owned())
}

async fn react_source_without_default_export_rejected() -> Result<String, String> {
    crate::check(
        has_mountable_react_export("export default function App() { return null; }"),
        "default export must be mountable",
    )?;
    crate::check(
        !has_mountable_react_export("export function helper() { return null; }"),
        "source without a default (or App) export must be refused",
    )?;
    Ok("mountable default export accepted; helper-only source refused".to_owned())
}

async fn svg_theme_resolves_palette_variables() -> Result<String, String> {
    let palette = ResolvedDesignPalette::from_snapshot(Some(&serde_json::json!({
        "color": { "primary": "#123abc" }
    })));
    let svg = "<svg viewBox=\"0 0 10 10\"><rect fill=\"var(--ds-accent)\"/></svg>";
    let themed = resolve_svg_theme(svg, &palette);
    crate::check(
        themed.contains("<style>:root{--ds-accent:#123abc;"),
        "svg theme must embed the resolved palette",
    )?;
    crate::check(
        resolve_svg_theme("<svg><rect fill=\"#123456\"/></svg>", &palette)
            == "<svg><rect fill=\"#123456\"/></svg>",
        "svg without theme variables must be unchanged",
    )?;
    Ok("svg theme resolved from the palette; plain svg untouched".to_owned())
}

async fn design_tokens_resolve_safely_and_report_unknown() -> Result<String, String> {
    let good = ResolvedDesignPalette::from_snapshot(Some(&serde_json::json!({
        "color": { "primary": "#123abc" }
    })));
    crate::check(good.accent == "#123abc", "valid token must resolve")?;
    let evil = ResolvedDesignPalette::from_snapshot(Some(&serde_json::json!({
        "color": { "primary": "#123abc; } body { display: none; } /*" }
    })));
    crate::check(
        evil.accent == ResolvedDesignPalette::default().accent
            && !evil.to_editorial_css().contains("display: none"),
        "css injection in a token must fall back to the default palette",
    )?;
    crate::check(
        unknown_token_paths(&serde_json::json!({
            "color": { "primary": "#111111", "brandPink": "#ff00aa" }
        })) == vec!["color.brandPink".to_owned()],
        "unknown token paths must be reported",
    )?;
    Ok("safe tokens resolved; injection fell back; unknown paths reported".to_owned())
}

/// Runs the fifty Prism scenarios in a stable order.
#[must_use]
pub(super) async fn run() -> Vec<ScenarioResult> {
    macro_rules! case {
        ($name:literal, $future:expr) => {
            crate::report($name, $future.await)
        };
    }
    let mut results = vec![
        case!(
            "manifest_key_is_tenant_prefixed",
            manifest_key_is_tenant_prefixed()
        ),
        case!(
            "manifest_key_includes_pinned_version",
            manifest_key_includes_pinned_version()
        ),
        case!(
            "manifest_path_traversal_rejected",
            manifest_path_traversal_rejected()
        ),
        case!(
            "manifest_absolute_path_rejected",
            manifest_absolute_path_rejected()
        ),
        case!(
            "manifest_entry_paths_are_unique",
            manifest_entry_paths_are_unique()
        ),
        case!(
            "data_rid_patch_replaces_only_target_element",
            data_rid_patch_replaces_only_target_element()
        ),
        case!(
            "data_rid_patch_ignores_commented_decoy",
            data_rid_patch_ignores_commented_decoy()
        ),
        case!(
            "data_rid_patch_rejects_missing_target",
            data_rid_patch_rejects_missing_target()
        ),
        case!(
            "data_rid_patch_rejects_duplicate_target",
            data_rid_patch_rejects_duplicate_target()
        ),
        case!(
            "data_rid_patch_rejects_script_content",
            data_rid_patch_rejects_script_content()
        ),
        case!(
            "data_rid_patch_rejects_parent_and_child",
            data_rid_patch_rejects_parent_and_child()
        ),
        case!("bridge_nonce_must_match", bridge_nonce_must_match()),
        case!("bridge_empty_nonce_rejected", bridge_empty_nonce_rejected()),
        case!(
            "bridge_requires_user_gesture",
            bridge_requires_user_gesture()
        ),
        case!(
            "signed_preview_round_trip_and_tamper_rejected",
            signed_preview_round_trip_and_tamper_rejected()
        ),
        case!(
            "signed_preview_rejects_expired_and_overlong_ttl",
            signed_preview_rejects_expired_and_overlong_ttl()
        ),
        case!(
            "public_share_token_verifies_and_flip_rejected",
            public_share_token_verifies_and_flip_rejected()
        ),
        case!("deck_empty_title_rejected", deck_empty_title_rejected()),
        case!("deck_zero_slides_rejected", deck_zero_slides_rejected()),
        case!("deck_41_slides_rejected", deck_41_slides_rejected()),
        case!("deck_9_bullets_rejected", deck_9_bullets_rejected()),
        case!(
            "deck_slide_number_out_of_order_rejected",
            deck_slide_number_out_of_order_rejected()
        ),
        case!(
            "deck_missing_bullets_rejected",
            deck_missing_bullets_rejected()
        ),
        case!(
            "layout_fonts_not_ready_rejected",
            layout_fonts_not_ready_rejected()
        ),
        case!(
            "layout_console_error_rejected",
            layout_console_error_rejected()
        ),
        case!(
            "layout_uncaught_exception_rejected",
            layout_uncaught_exception_rejected()
        ),
        case!(
            "layout_horizontal_overflow_rejected",
            layout_horizontal_overflow_rejected()
        ),
        case!(
            "layout_clipped_element_rejected",
            layout_clipped_element_rejected()
        ),
        case!(
            "split_metric_splits_value_and_label",
            split_metric_splits_value_and_label()
        ),
        case!(
            "split_columns_marker_and_middle",
            split_columns_marker_and_middle()
        ),
        case!(
            "deck_html_renders_validated_deck",
            deck_html_renders_validated_deck()
        ),
        case!(
            "html_preview_escapes_title_and_adds_bridge",
            html_preview_escapes_title_and_adds_bridge()
        ),
        case!(
            "markdown_raw_html_is_escaped",
            markdown_raw_html_is_escaped()
        ),
        case!(
            "markdown_javascript_link_refused",
            markdown_javascript_link_refused()
        ),
        case!("svg_bare_ampersand_rejected", svg_bare_ampersand_rejected()),
        case!(
            "react_source_without_default_export_rejected",
            react_source_without_default_export_rejected()
        ),
        case!(
            "svg_theme_resolves_palette_variables",
            svg_theme_resolves_palette_variables()
        ),
        case!(
            "design_tokens_resolve_safely_and_report_unknown",
            design_tokens_resolve_safely_and_report_unknown()
        ),
    ];
    results.extend(super::prism_replay::run().await);
    results
}
