//! Carries a version's resolved theme inside an exported SVG.
//!
//! An SVG shown as an image (downloaded, shared, or rasterised) has no page around it, so
//! `var(--ds-*)` references inside it resolve to nothing. Embedding the palette as a `:root`
//! style in the SVG itself makes the file look the same anywhere.

use crate::design_tokens::ResolvedDesignPalette;

/// Returns `svg` with a `<style>` defining every `--ds-*` variable from `palette` inserted
/// as the first child of the root `<svg>` element, where the drawing's own styles still win.
/// A document with no `<svg>` tag, or one that uses no theme variable, is returned unchanged.
#[must_use]
pub fn resolve_svg_theme(svg: &str, palette: &ResolvedDesignPalette) -> String {
    if !svg.contains("--ds-") {
        return svg.to_owned();
    }
    let lower = svg.to_ascii_lowercase();
    let Some(svg_at) = lower.find("<svg") else {
        return svg.to_owned();
    };
    // Find the end of the opening tag, ignoring `>` inside quoted attribute values.
    let bytes = svg.as_bytes();
    let mut quote: Option<u8> = None;
    let mut open_end: Option<usize> = None;
    for (i, byte) in bytes.iter().enumerate().skip(svg_at) {
        match quote {
            Some(q) if *byte == q => quote = None,
            Some(_) => {}
            None if *byte == b'"' || *byte == b'\'' => quote = Some(*byte),
            None if *byte == b'>' => {
                open_end = Some(i + 1);
                break;
            }
            None => {}
        }
    }
    let Some(insert_at) = open_end else {
        return svg.to_owned();
    };
    let mut declarations = String::new();
    for (name, value) in palette.to_var_map() {
        declarations.push_str(&name);
        declarations.push(':');
        declarations.push_str(&value);
        declarations.push(';');
    }
    // Palette values are allowlisted in `design_tokens`, so none can close the element.
    let style = format!("<style>:root{{{declarations}}}</style>");
    // Already themed, or an empty `<svg/>` with no inside to carry a style.
    if svg.contains(&style) || svg[..insert_at].ends_with("/>") {
        return svg.to_owned();
    }
    let mut out = String::with_capacity(svg.len() + style.len());
    out.push_str(&svg[..insert_at]);
    out.push_str(&style);
    out.push_str(&svg[insert_at..]);
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::resolve_svg_theme;
    use crate::design_tokens::ResolvedDesignPalette;

    #[test]
    fn an_svg_using_theme_variables_carries_the_resolved_values() {
        let palette = ResolvedDesignPalette::from_snapshot(Some(&json!({
            "color": { "primary": "#123abc", "paper": "#efe9dc" }
        })));
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="var(--ds-accent)"/><rect width="5" height="5" fill="var(--ds-bg)"/></svg>"#;
        let out = resolve_svg_theme(svg, &palette);
        assert!(out.contains("<style>:root{--ds-accent:#123abc;"), "{out}");
        assert!(out.contains("--ds-bg:#efe9dc;"), "{out}");
        // The style sits inside the svg, before its shapes, and the shapes are untouched.
        let style_at = out.find("<style>").unwrap_or(usize::MAX);
        let rect_at = out.find("<rect").unwrap_or(usize::MAX);
        assert!(style_at < rect_at, "{out}");
        assert!(out.contains(r#"fill="var(--ds-accent)""#), "{out}");
    }

    #[test]
    fn a_snapshotless_svg_gets_the_default_palette_and_an_xml_declaration_survives() {
        let svg = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<svg viewBox=\"0 0 1 1\"><circle fill=\"var(--ds-accent)\"/></svg>";
        let out = resolve_svg_theme(svg, &ResolvedDesignPalette::default());
        assert!(out.starts_with("<?xml"), "{out}");
        assert!(out.contains("--ds-accent:#c2613a;"), "{out}");
    }

    #[test]
    fn a_drawing_that_sets_one_variable_itself_still_gets_the_others_first() {
        let svg = "<svg><style>:root{--ds-bg:#fff}</style><rect fill=\"var(--ds-accent)\"/></svg>";
        let out = resolve_svg_theme(svg, &ResolvedDesignPalette::default());
        let theirs = out.find(":root{--ds-bg:#fff}").unwrap_or(0);
        let ours = out.find("--ds-accent:#c2613a;").unwrap_or(usize::MAX);
        assert!(ours < theirs, "{out}");
        assert_eq!(
            resolve_svg_theme(&out, &ResolvedDesignPalette::default()),
            out
        );
    }

    #[test]
    fn documents_without_theme_variables_or_an_inside_are_untouched() {
        assert_eq!(
            resolve_svg_theme("<p>hi</p>", &ResolvedDesignPalette::default()),
            "<p>hi</p>"
        );
        for svg in [
            "<svg><rect fill=\"#123\"/></svg>",
            "<svg style=\"color:var(--ds-accent)\"/>",
        ] {
            assert_eq!(
                resolve_svg_theme(svg, &ResolvedDesignPalette::default()),
                svg
            );
        }
    }
}
