//! The real-browser deck layout audit receives the version's saved design palette.
use std::error::Error;
use std::os::unix::fs::PermissionsExt;

use agents_sandbox::{
    DeckDocument, DockerSandboxExecutor, ResolvedDesignPalette, SandboxBackendMode,
    SandboxRuntimeConfig, evaluate_layout_guard,
};
use serde_json::json;
use uuid::Uuid;

#[tokio::test]
async fn deck_layout_audit_receives_the_saved_palette() -> Result<(), Box<dyn Error>> {
    let root =
        std::env::temp_dir().join(format!("rantai-audit-palette-{}", Uuid::now_v7().simple()));
    tokio::fs::create_dir_all(&root).await?;
    let fake = root.join("fake-docker");
    let script = r#"#!/bin/sh
in=""
out=""
for a in "$@"; do
  case "$a" in
    *:/work/in:ro) in="${a%:/work/in:ro}";;
    *:/work/out:rw) out="${a%:/work/out:rw}";;
  esac
done
if grep -q -- '--ds-accent:#123abc' "$in/deck.html"; then
  printf '%s' '{"fontsReady":true,"consoleErrors":[],"uncaughtExceptions":[],"horizontalOverflowPx":0,"clippedElements":[]}' > "$out/report.json"
else
  printf '%s' '{"fontsReady":true,"consoleErrors":["saved palette missing"],"uncaughtExceptions":[],"horizontalOverflowPx":0,"clippedElements":[]}' > "$out/report.json"
fi
exit 0
"#;
    tokio::fs::write(&fake, script).await?;
    let mut perms = tokio::fs::metadata(&fake).await?.permissions();
    perms.set_mode(0o755);
    tokio::fs::set_permissions(&fake, perms).await?;
    let executor = DockerSandboxExecutor::new(SandboxRuntimeConfig {
        mode: SandboxBackendMode::Docker,
        docker_bin: fake.to_string_lossy().into_owned(),
        ..SandboxRuntimeConfig::default()
    });
    let deck: DeckDocument = serde_json::from_value(json!({
        "title": "Palette Audit",
        "themeId": "default",
        "aspectRatio": "16:9",
        "slides": [{
            "slideNumber": 1, "layoutKind": "bullets", "heading": "Heading",
            "bullets": ["One"], "speakerNotes": null
        }]
    }))?;
    let palette = ResolvedDesignPalette::from_snapshot(Some(&json!({
        "color": { "primary": "#123abc" }
    })));
    let report = executor
        .audit_deck_in_browser_with_palette(&deck, &palette)
        .await?;
    assert_eq!(
        evaluate_layout_guard(&report),
        Ok(()),
        "saved palette must reach the audit HTML: {report:?}"
    );

    // Control: without the saved palette the same audit does not see it.
    let default_report = executor.audit_deck_in_browser(&deck).await?;
    assert!(
        evaluate_layout_guard(&default_report).is_err(),
        "default palette control must not contain the saved accent"
    );
    let _ = tokio::fs::remove_dir_all(&root).await;
    Ok(())
}
