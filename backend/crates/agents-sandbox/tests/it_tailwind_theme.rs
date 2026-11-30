//! Regression test for Tailwind v4 candidate extraction, `@theme inline` semantic utilities,
//! and `@layer base` cascade ordering inside the live offline sandbox runtime.
//!
//! Specifically guards against the regex bug that silently dropped `bg-[var(--ds-accent)]`,
//! `text-[var(--ds-muted)]`, `bg-[var(--ds-bg)]/90`, `hover:text-[var(--ds-text)]`, and
//! `w-[calc(100%-2rem)]` (51 occurrences on the Taichan Solo landing page).

use std::error::Error;

use agents_sandbox::{DockerSandboxExecutor, ResolvedDesignPalette};
use serde_json::json;

#[tokio::test]
async fn tailwind_v4_extracts_arbitrary_var_calc_and_semantic_theme_utilities()
-> Result<(), Box<dyn Error>> {
    let executor = DockerSandboxExecutor::default();
    let status = executor.probe_status().await;
    if !status.web_image_ready {
        return Ok(());
    }

    let tsx = r#"
import { useState } from "react";
export default function App() {
  const [active, setActive] = useState(true);
  return (
    <div className="min-h-screen bg-[var(--ds-bg)] text-[var(--ds-text)] bg-canvas">
      <header className="sticky top-0 bg-[var(--ds-bg)]/90 bg-canvas/90 border-b border-hairline">
        <a className="text-[var(--ds-muted)] hover:text-[var(--ds-text)]">Menu</a>
      </header>
      <main className="mx-auto max-w-5xl p-6">
        <h1 className="font-display text-5xl font-bold tracking-tight text-ink">
          Sate Taichan <span className="text-[var(--ds-accent)]">Solo</span>
        </h1>
        <p className="text-muted">Bakar arang asli</p>
        <button
          onClick={() => setActive(!active)}
          className={`rounded-full px-6 py-3 ${
            active
              ? "bg-[var(--ds-accent)] text-white"
              : "bg-accent text-white bg-(--ds-accent)"
          }`}
        >
          Pesan Sekarang
        </button>
        <aside className="fixed bottom-4 w-[calc(100%-2rem)] rounded-card bg-surface shadow-[0_8px_24px_rgba(0,0,0,0.08)]">
          Cart
        </aside>
      </main>
    </div>
  );
}
"#;

    let palette = ResolvedDesignPalette::from_snapshot(Some(&json!({
        "tokensJson": {
            "color": { "primary": "#b45309", "background": "#faf9f6", "text": "#18181b" },
            "typography": { "displayFont": "Georgia", "bodyFont": "Inter" }
        }
    })));

    let built = executor
        .build_react_preview_with_palette(tsx, "Taichan Regression", &palette)
        .await?;

    // Extract ONLY the <style> block so bundled JS strings never cause false positives.
    let style_start = built.html.find("<style>").ok_or("missing <style> block")? + "<style>".len();
    let after_open = built
        .html
        .get(style_start..)
        .ok_or("invalid style offset")?;
    let style_len = after_open
        .find("</style>")
        .ok_or("missing </style> close")?;
    let css = after_open.get(..style_len).ok_or("invalid style slice")?;

    // 1. Every arbitrary var()/calc()/rgba()/opacity utility must compile into the stylesheet.
    for needle in [
        r"bg-\[var\(--ds-accent\)\]",
        r"text-\[var\(--ds-accent\)\]",
        r"text-\[var\(--ds-muted\)\]",
        r"hover\:text-\[var\(--ds-text\)\]",
        r"bg-\[var\(--ds-bg\)\]\/90",
        r"bg-\[var\(--ds-bg\)\]",
        r"text-\[var\(--ds-text\)\]",
        r"w-\[calc\(100\%-2rem\)\]",
        r"shadow-\[0_8px_24px_rgba\(0\,0\,0\,0\.08\)\]",
        r"bg-\(--ds-accent\)",
    ] {
        assert!(
            css.contains(needle),
            "compiled CSS is missing arbitrary utility `{needle}`"
        );
    }

    // 2. Semantic `@theme inline` utilities bound to `--ds-*` must compile cleanly.
    for semantic in [
        ".bg-canvas",
        ".bg-canvas\\/90",
        ".bg-surface",
        ".bg-accent",
        ".text-ink",
        ".text-muted",
        ".border-hairline",
        ".font-display",
        ".rounded-card",
        ".tracking-tight",
    ] {
        assert!(
            css.contains(semantic),
            "compiled CSS is missing semantic @theme utility `{semantic}`"
        );
    }

    // 3. Editorial defaults must live inside `@layer base` so Tailwind `@layer utilities` always wins.
    assert!(
        css.contains("@layer base{html,body,#root"),
        "editorial base styles must be wrapped in @layer base"
    );
    assert!(css.contains("--ds-accent:#b45309"));

    Ok(())
}
