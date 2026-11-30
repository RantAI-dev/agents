//! Safe Design System token extraction for offline Prism renderers (React, HTML, Mermaid, Deck).
//!
//! Converts a version-pinned `design_snapshot_json` into sanitized CSS custom properties and
//! Mermaid v11 `themeVariables`. Untrusted token values are strictly allowlisted so they can never
//! break out of `<style>` or inject arbitrary CSS/JS.

use serde_json::{Value, json};

/// Resolved, CSS-safe visual palette applied to a compiled Prism preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDesignPalette {
    pub bg: String,
    pub surface: String,
    pub text: String,
    pub muted: String,
    pub accent: String,
    pub accent_soft: String,
    pub border: String,
    pub font_sans: String,
    pub font_display: String,
    pub font_mono: String,
    pub radius: String,
}

impl Default for ResolvedDesignPalette {
    fn default() -> Self {
        // Warm editorial neutral default matching RantAI / Claude-grade calm craft.
        Self {
            bg: "#faf9f6".to_owned(),
            surface: "#ffffff".to_owned(),
            text: "#18181b".to_owned(),
            muted: "#52525b".to_owned(),
            accent: "#c2613a".to_owned(),
            accent_soft: "#f7ebe5".to_owned(),
            border: "#e4e4e7".to_owned(),
            font_sans: "Inter, ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif".to_owned(),
            font_display: "Georgia, 'Iowan Old Style', 'Times New Roman', ui-serif, serif".to_owned(),
            font_mono: "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace".to_owned(),
            radius: "12px".to_owned(),
        }
    }
}

fn sanitize_color(raw: Option<&str>, fallback: &str) -> String {
    let Some(s) = raw
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 48)
    else {
        return fallback.to_owned();
    };
    let is_hex = s.starts_with('#')
        && matches!(s.len(), 4 | 5 | 7 | 9)
        && s[1..].bytes().all(|b| b.is_ascii_hexdigit());
    let is_fn = (s.starts_with("rgb(")
        || s.starts_with("rgba(")
        || s.starts_with("hsl(")
        || s.starts_with("hsla("))
        && s.ends_with(')')
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'(' | b')' | b',' | b'.' | b'%' | b' ' | b'/')
        });
    if is_hex || is_fn {
        s.to_owned()
    } else {
        fallback.to_owned()
    }
}

fn sanitize_font(raw: Option<&str>, fallback: &str) -> String {
    let Some(s) = raw
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 120)
    else {
        return fallback.to_owned();
    };
    let safe = s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b',' | b'\'' | b'_'));
    if safe {
        format!("{s}, {fallback}")
    } else {
        fallback.to_owned()
    }
}

fn sanitize_radius(raw: Option<&str>, fallback: &str) -> String {
    let Some(s) = raw
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 16)
    else {
        return fallback.to_owned();
    };
    let valid = (s.ends_with("px") || s.ends_with("rem"))
        && s.trim_end_matches("px")
            .trim_end_matches("rem")
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.');
    if valid {
        s.to_owned()
    } else {
        fallback.to_owned()
    }
}

fn pick_str<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for &key in keys {
        if let Some(v) = obj.get(key).and_then(Value::as_str)
            && !v.trim().is_empty()
        {
            return Some(v);
        }
    }
    None
}

impl ResolvedDesignPalette {
    /// Extracts a CSS-safe palette from a persisted `design_snapshot_json` (either raw tokens or
    /// `{ name, tokensJson, rulesMarkdown }` snapshot envelope).
    #[must_use]
    pub fn from_snapshot(snapshot: Option<&Value>) -> Self {
        let base = Self::default();
        let Some(root) = snapshot else {
            return base;
        };
        let tokens = root
            .get("tokensJson")
            .or_else(|| root.get("tokens"))
            .unwrap_or(root);
        let color = tokens.get("color").unwrap_or(&Value::Null);
        let typo = tokens.get("typography").unwrap_or(&Value::Null);
        let radius = tokens.get("radius").unwrap_or(&Value::Null);

        let accent = sanitize_color(
            pick_str(color, &["accent", "primary", "brand"]),
            &base.accent,
        );
        Self {
            bg: sanitize_color(pick_str(color, &["background", "bg", "canvas"]), &base.bg),
            surface: sanitize_color(
                pick_str(color, &["surface", "card", "elevated"]),
                &base.surface,
            ),
            text: sanitize_color(
                pick_str(color, &["text", "foreground", "ink", "primaryText"]),
                &base.text,
            ),
            muted: sanitize_color(
                pick_str(color, &["muted", "textMuted", "secondaryText", "subtle"]),
                &base.muted,
            ),
            accent_soft: sanitize_color(
                pick_str(color, &["accentSoft", "primarySoft", "tint"]),
                &base.accent_soft,
            ),
            accent,
            border: sanitize_color(
                pick_str(color, &["border", "hairline", "divider"]),
                &base.border,
            ),
            font_sans: sanitize_font(
                pick_str(typo, &["bodyFont", "sans", "fontFamily"]),
                &base.font_sans,
            ),
            font_display: sanitize_font(
                pick_str(typo, &["displayFont", "headingFont", "serif"]),
                &base.font_display,
            ),
            font_mono: sanitize_font(
                pick_str(typo, &["monoFont", "mono", "codeFont"]),
                &base.font_mono,
            ),
            radius: sanitize_radius(
                pick_str(radius, &["md", "card", "base", "default"]),
                &base.radius,
            ),
        }
    }

    /// Emits `:root` CSS custom properties and calm editorial typography defaults wrapped in
    /// `@layer base` so Tailwind v4 `@layer utilities` (`tracking-tight`, `bg-*`, etc.) always win.
    #[must_use]
    pub fn to_editorial_css(&self) -> String {
        format!(
            ":root{{\
             --ds-bg:{bg};--ds-surface:{surface};--ds-text:{text};--ds-muted:{muted};\
             --ds-accent:{accent};--ds-accent-soft:{accent_soft};--ds-border:{border};\
             --ds-font-sans:{font_sans};--ds-font-display:{font_display};--ds-font-mono:{font_mono};\
             --ds-radius:{radius}}}\
             @layer base{{\
             html,body,#root{{min-height:100%;margin:0}}\
             body{{font-family:var(--ds-font-sans);background:var(--ds-bg);color:var(--ds-text);\
             -webkit-font-smoothing:antialiased;text-rendering:optimizeLegibility;\
             font-feature-settings:'cv02','cv03','cv04','cv11'}}\
             h1,h2,h3{{text-wrap:balance;letter-spacing:-0.02em}}\
             table,td,th,[data-tabular]{{font-variant-numeric:tabular-nums}}\
             svg text{{font-family:var(--ds-font-sans)}}}}",
            bg = self.bg,
            surface = self.surface,
            text = self.text,
            muted = self.muted,
            accent = self.accent,
            accent_soft = self.accent_soft,
            border = self.border,
            font_sans = self.font_sans,
            font_display = self.font_display,
            font_mono = self.font_mono,
            radius = self.radius,
        )
    }

    /// Produces Mermaid v11 `theme: "base"` variables matching the active palette.
    #[must_use]
    pub fn to_mermaid_theme_vars(&self) -> Value {
        json!({
            "background": self.bg,
            "primaryColor": self.surface,
            "primaryTextColor": self.text,
            "primaryBorderColor": self.accent,
            "secondaryColor": self.accent_soft,
            "secondaryTextColor": self.text,
            "secondaryBorderColor": self.border,
            "tertiaryColor": self.bg,
            "tertiaryTextColor": self.muted,
            "tertiaryBorderColor": self.border,
            "lineColor": self.muted,
            "textColor": self.text,
            "mainBkg": self.surface,
            "nodeBorder": self.border,
            "clusterBkg": self.bg,
            "clusterBorder": self.border,
            "edgeLabelBackground": self.surface,
            "fontFamily": self.font_sans,
            "fontSize": "14px",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_custom_tokens_compile_safely() {
        let def = ResolvedDesignPalette::from_snapshot(None);
        assert_eq!(def.bg, "#faf9f6");
        assert!(def.to_editorial_css().contains("--ds-accent:#c2613a"));

        let custom = json!({
            "name": "Acme Editorial",
            "tokensJson": {
                "color": { "primary": "#1d4ed8", "background": "#f8fafc", "text": "#0f172a" },
                "typography": { "bodyFont": "Plus Jakarta Sans", "displayFont": "Newsreader" },
                "radius": { "md": "16px" }
            }
        });
        let p = ResolvedDesignPalette::from_snapshot(Some(&custom));
        assert_eq!(p.accent, "#1d4ed8");
        assert_eq!(p.bg, "#f8fafc");
        assert!(p.font_sans.starts_with("Plus Jakarta Sans,"));
        assert_eq!(p.radius, "16px");
    }

    #[test]
    fn rejects_css_injection_in_design_tokens() {
        let evil = json!({
            "color": { "primary": "red;}</style><script>alert(1)</script>" },
            "typography": { "bodyFont": "Inter; background:url(https://evil)" },
            "radius": { "md": "12px; color:red" }
        });
        let p = ResolvedDesignPalette::from_snapshot(Some(&evil));
        let css = p.to_editorial_css();
        assert!(!css.contains("<script>"));
        assert!(!css.contains("evil"));
        assert_eq!(p.accent, ResolvedDesignPalette::default().accent);
        assert_eq!(p.radius, ResolvedDesignPalette::default().radius);
    }
}
