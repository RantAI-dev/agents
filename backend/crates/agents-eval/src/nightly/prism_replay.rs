//! Recorded-answer replay scenarios for the Prism nightly category.
//!
//! Each fixture under `fixtures/prism/` is a recorded assistant answer run
//! through the real `<rantai-artifact>` parser (`agents-sandbox`), then the
//! production validator/renderer for its kind. Good answers cover all eight
//! kinds; the bad ones pin the parser's incomplete/fenced/nested behaviours.

use agents_prism::{PrismKind, svg_diagnostics, validate_scene};
use agents_sandbox::artifact_tags::{ParsedArtifact, kind_slug, parse_answer_artifacts};
use agents_sandbox::markdown::render_markdown_document;
use agents_sandbox::render::build_mermaid_entry_source;
use agents_sandbox::{
    DeckDocument, ResolvedDesignPalette, has_mountable_react_export, render_deck_html,
    resolve_svg_theme, validate_deck, wrap_html_preview,
};

use crate::ScenarioResult;

const CSP: &str = "default-src 'none'; img-src data: blob:; connect-src 'none'";

const GOOD_REACT: &str = include_str!("../../fixtures/prism/good-react.txt");
const GOOD_HTML: &str = include_str!("../../fixtures/prism/good-html.txt");
const GOOD_SVG: &str = include_str!("../../fixtures/prism/good-svg.txt");
const GOOD_MERMAID: &str = include_str!("../../fixtures/prism/good-mermaid.txt");
const GOOD_DECK: &str = include_str!("../../fixtures/prism/good-deck.txt");
const GOOD_MOTION: &str = include_str!("../../fixtures/prism/good-motion.txt");
const GOOD_CODE: &str = include_str!("../../fixtures/prism/good-code.txt");
const GOOD_MARKDOWN: &str = include_str!("../../fixtures/prism/good-markdown.txt");
const BROKEN_BEFORE_CLOSE: &str = include_str!("../../fixtures/prism/broken-before-close.txt");
const FENCED_EXAMPLE: &str = include_str!("../../fixtures/prism/fenced-example.txt");
const NESTED_FENCE_README: &str = include_str!("../../fixtures/prism/nested-fence-readme.txt");
const QUOTED_GT: &str = include_str!("../../fixtures/prism/quoted-gt.txt");

fn only_artifact(content: &str) -> Result<ParsedArtifact, String> {
    let artifacts = parse_answer_artifacts(content);
    crate::check(
        artifacts.len() == 1,
        &format!("expected exactly one artifact, got {}", artifacts.len()),
    )?;
    match artifacts.into_iter().next() {
        Some(artifact) => Ok(artifact),
        None => Err("expected exactly one artifact".to_owned()),
    }
}

async fn replay_good_react() -> Result<String, String> {
    let artifact = only_artifact(GOOD_REACT)?;
    crate::check(
        artifact.kind == PrismKind::React && !artifact.incomplete,
        "replay react must parse as a complete react artifact",
    )?;
    crate::check(
        has_mountable_react_export(&artifact.body) && artifact.body.contains("Replay counter"),
        "replay react body must export a mountable component",
    )?;
    Ok("recorded react answer parsed and mountable".to_owned())
}

async fn replay_good_html() -> Result<String, String> {
    let artifact = only_artifact(GOOD_HTML)?;
    crate::check(
        artifact.kind == PrismKind::Html && !artifact.incomplete,
        "replay html must parse as a complete html artifact",
    )?;
    crate::check(
        wrap_html_preview(&artifact.body, &artifact.title).contains("Replay page marker"),
        "replay html body must render in the preview wrapper",
    )?;
    Ok("recorded html answer parsed and wrapped".to_owned())
}

async fn replay_good_svg() -> Result<String, String> {
    let artifact = only_artifact(GOOD_SVG)?;
    crate::check(
        artifact.kind == PrismKind::Svg && !artifact.incomplete,
        "replay svg must parse as a complete svg artifact",
    )?;
    crate::check(
        svg_diagnostics(&artifact.body).is_empty(),
        "replay svg body must pass svg diagnostics",
    )?;
    crate::check(
        resolve_svg_theme(&artifact.body, &ResolvedDesignPalette::default())
            .contains("--ds-accent:#c2613a;"),
        "replay svg must theme from the default palette",
    )?;
    Ok("recorded svg answer parsed, diagnosed and themed".to_owned())
}

async fn replay_good_mermaid() -> Result<String, String> {
    let artifact = only_artifact(GOOD_MERMAID)?;
    crate::check(
        artifact.kind == PrismKind::Mermaid && !artifact.incomplete,
        "replay mermaid must parse as a complete mermaid artifact",
    )?;
    crate::check(
        build_mermaid_entry_source(&artifact.body).contains("flowchart TD"),
        "replay mermaid body must reach the mermaid entry source",
    )?;
    Ok("recorded mermaid answer parsed into its entry source".to_owned())
}

async fn replay_good_deck() -> Result<String, String> {
    let artifact = only_artifact(GOOD_DECK)?;
    crate::check(
        artifact.kind == PrismKind::Deck && !artifact.incomplete,
        "replay deck must parse as a complete deck artifact",
    )?;
    let deck: DeckDocument = serde_json::from_str(&artifact.body)
        .map_err(|e| format!("replay deck body must parse: {e}"))?;
    crate::check(
        validate_deck(&deck).is_ok(),
        "replay deck body must validate",
    )?;
    crate::check(
        render_deck_html(&deck, false).contains("Highlights"),
        "replay deck must render its slides",
    )?;
    Ok("recorded deck answer parsed, validated and rendered".to_owned())
}

async fn replay_good_motion() -> Result<String, String> {
    let artifact = only_artifact(GOOD_MOTION)?;
    crate::check(
        artifact.kind == PrismKind::Motion && !artifact.incomplete,
        "replay motion must parse as a complete motion artifact",
    )?;
    crate::check(
        validate_scene(
            artifact.body.as_bytes(),
            agents_prism::ValidateOptions { max_schema: 1 },
        )
        .is_ok(),
        "replay motion body must validate",
    )?;
    Ok("recorded motion answer parsed and validated".to_owned())
}

async fn replay_good_code() -> Result<String, String> {
    let artifact = only_artifact(GOOD_CODE)?;
    crate::check(
        artifact.kind == PrismKind::Code && !artifact.incomplete,
        "replay code must parse as a complete code artifact",
    )?;
    crate::check(
        artifact.language.map(|l| l.as_str()) == Some("python"),
        "replay code language must be python",
    )?;
    crate::check(
        artifact.body.contains("replay code marker"),
        "replay code body must be preserved",
    )?;
    Ok("recorded code answer parsed with its language".to_owned())
}

async fn replay_good_markdown() -> Result<String, String> {
    let artifact = only_artifact(GOOD_MARKDOWN)?;
    crate::check(
        artifact.kind == PrismKind::Markdown && !artifact.incomplete,
        "replay markdown must parse as a complete markdown artifact",
    )?;
    let html = render_markdown_document(&artifact.body, CSP);
    crate::check(
        html.contains("<h1>Replay notes</h1>") && html.contains("<strong>bold</strong>"),
        "replay markdown body must render",
    )?;
    Ok("recorded markdown answer parsed and rendered".to_owned())
}

async fn replay_broken_before_closing_tag() -> Result<String, String> {
    let artifact = only_artifact(BROKEN_BEFORE_CLOSE)?;
    crate::check(
        artifact.incomplete && artifact.kind == PrismKind::Html,
        "answer cut off before the closing tag must be marked incomplete",
    )?;
    crate::check(
        artifact.body.contains("Hel"),
        "incomplete body must keep the streamed prefix",
    )?;
    Ok("broken-off answer marked incomplete".to_owned())
}

async fn replay_fenced_example_gives_no_prism() -> Result<String, String> {
    crate::check(
        parse_answer_artifacts(FENCED_EXAMPLE).is_empty(),
        "an example tag inside a code fence must give no Prism",
    )?;
    Ok("fenced example produced no artifact".to_owned())
}

async fn replay_nested_fence_readme_keeps_after_content() -> Result<String, String> {
    let artifact = only_artifact(NESTED_FENCE_README)?;
    crate::check(
        artifact.kind == PrismKind::Markdown && !artifact.incomplete,
        "nested-fence readme must parse as one complete markdown artifact",
    )?;
    crate::check(
        artifact.body.contains("# Demo")
            && artifact.body.contains("run();")
            && artifact.body.contains("After the nested fence."),
        "nothing after the nested fence may be lost",
    )?;
    Ok("readme kept the content after its nested fence".to_owned())
}

async fn replay_quoted_gt_in_attribute() -> Result<String, String> {
    let artifact = only_artifact(QUOTED_GT)?;
    crate::check(
        artifact.title == "A > B",
        "a quoted > in an attribute must not end the opening tag",
    )?;
    crate::check(
        artifact.body.contains("quoted marker body") && !artifact.incomplete,
        "quoted-gt artifact body must be complete",
    )?;
    Ok("quoted > kept inside the title attribute".to_owned())
}

async fn replay_covers_all_eight_kinds() -> Result<String, String> {
    let goods = [
        GOOD_REACT,
        GOOD_HTML,
        GOOD_SVG,
        GOOD_MERMAID,
        GOOD_DECK,
        GOOD_MOTION,
        GOOD_CODE,
        GOOD_MARKDOWN,
    ];
    let mut kinds: Vec<&'static str> = Vec::new();
    for content in goods {
        let artifact = only_artifact(content)?;
        kinds.push(kind_slug(artifact.kind));
    }
    for expected in [
        "react", "html", "svg", "mermaid", "deck", "motion", "code", "markdown",
    ] {
        crate::check(
            kinds.contains(&expected),
            &format!("no replay scenario for kind {expected}"),
        )?;
    }
    Ok("all eight kinds have a recorded replay scenario".to_owned())
}

/// Runs the twelve replay scenarios in a stable order.
#[must_use]
pub(super) async fn run() -> Vec<ScenarioResult> {
    macro_rules! case {
        ($name:literal, $future:expr) => {
            crate::report($name, $future.await)
        };
    }
    vec![
        case!("replay_good_react", replay_good_react()),
        case!("replay_good_html", replay_good_html()),
        case!("replay_good_svg", replay_good_svg()),
        case!("replay_good_mermaid", replay_good_mermaid()),
        case!("replay_good_deck", replay_good_deck()),
        case!("replay_good_motion", replay_good_motion()),
        case!("replay_good_code", replay_good_code()),
        case!("replay_good_markdown", replay_good_markdown()),
        case!(
            "replay_broken_before_closing_tag",
            replay_broken_before_closing_tag()
        ),
        case!(
            "replay_fenced_example_gives_no_prism",
            replay_fenced_example_gives_no_prism()
        ),
        case!(
            "replay_nested_fence_readme_keeps_after_content",
            replay_nested_fence_readme_keeps_after_content()
        ),
        case!(
            "replay_quoted_gt_in_attribute",
            replay_quoted_gt_in_attribute()
        ),
        case!(
            "replay_covers_all_eight_kinds",
            replay_covers_all_eight_kinds()
        ),
    ]
}
