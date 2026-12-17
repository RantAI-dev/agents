//! Safe Design System token extraction for offline Prism renderers (React, HTML, Mermaid, Deck).
//!
//! Converts a version-pinned `design_snapshot_json` into sanitized CSS custom properties and
//! Mermaid v11 `themeVariables`. Untrusted token values are strictly allowlisted so they can never
//! break out of `<style>` or inject arbitrary CSS/JS.

use std::collections::BTreeMap;

use serde_json::{Value, json};

/// Token keys the renderers read, by group. Anything outside these lists in a saved design
/// system has no effect, so the design-system response reports it as a warning.
const COLOR_KEYS: &[&str] = &[
    "paper",
    "background",
    "bg",
    "canvas",
    "surface",
    "card",
    "elevated",
    "text",
    "foreground",
    "ink",
    "primaryText",
    "muted",
    "textMuted",
    "secondaryText",
    "subtle",
    "accent",
    "primary",
    "brand",
    "accentSoft",
    "primarySoft",
    "tint",
    "border",
    "hairline",
    "divider",
];
const TYPOGRAPHY_KEYS: &[&str] = &[
    "bodyFont",
    "sans",
    "fontFamily",
    "body",
    "displayFont",
    "headingFont",
    "serif",
    "display",
    "monoFont",
    "mono",
    "codeFont",
];
const FONT_KEYS: &[&str] = &["body", "sans", "display", "serif", "mono"];
const RADIUS_KEYS: &[&str] = &["md", "card", "base", "default"];
const KNOWN_GROUPS: &[(&str, &[&str])] = &[
    ("color", COLOR_KEYS),
    ("typography", TYPOGRAPHY_KEYS),
    ("font", FONT_KEYS),
    ("radius", RADIUS_KEYS),
];

/// Reports token paths (for example `color.brandPink`) that no renderer reads, so a design
/// system can warn about them without refusing the save.
#[must_use]
pub fn unknown_token_paths(tokens: &Value) -> Vec<String> {
    let inner = tokens
        .get("tokensJson")
        .or_else(|| tokens.get("tokens"))
        .unwrap_or(tokens);
    let Some(obj) = inner.as_object() else {
        return Vec::new();
    };
    let mut warnings = Vec::new();
    for (group, value) in obj {
        match KNOWN_GROUPS
            .iter()
            .find(|(name, _)| *name == group.as_str())
        {
            None => warnings.push(group.clone()),
            Some((_, keys)) => {
                if let Some(sub) = value.as_object() {
                    for key in sub.keys() {
                        if !keys.contains(&key.as_str()) {
                            warnings.push(format!("{group}.{key}"));
                        }
                    }
                }
            }
        }
    }
    warnings.sort();
    warnings
}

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
        let font_group = tokens.get("font").unwrap_or(&Value::Null);
        let radius = tokens.get("radius").unwrap_or(&Value::Null);

        let accent = sanitize_color(
            pick_str(color, &["accent", "primary", "brand"]),
            &base.accent,
        );
        Self {
            // `paper` is the stylesheet name for the background value.
            bg: sanitize_color(
                pick_str(color, &["paper", "background", "bg", "canvas"]),
                &base.bg,
            ),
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
            // `font.body` / `font.display` (and their typography spellings) name the same fonts.
            font_sans: sanitize_font(
                pick_str(typo, &["bodyFont", "sans", "fontFamily", "body"])
                    .or_else(|| pick_str(font_group, &["body", "sans"])),
                &base.font_sans,
            ),
            font_display: sanitize_font(
                pick_str(typo, &["displayFont", "headingFont", "serif", "display"])
                    .or_else(|| pick_str(font_group, &["display", "serif"])),
                &base.font_display,
            ),
            font_mono: sanitize_font(
                pick_str(typo, &["monoFont", "mono", "codeFont"])
                    .or_else(|| pick_str(font_group, &["mono"])),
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

    /// The resolved theme as `--ds-*` custom-property names and values, for viewers (such as
    /// the web SVG viewer) that render outside a page carrying the palette CSS.
    #[must_use]
    pub fn to_var_map(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("--ds-bg".to_owned(), self.bg.clone()),
            ("--ds-surface".to_owned(), self.surface.clone()),
            ("--ds-text".to_owned(), self.text.clone()),
            ("--ds-muted".to_owned(), self.muted.clone()),
            ("--ds-accent".to_owned(), self.accent.clone()),
            ("--ds-accent-soft".to_owned(), self.accent_soft.clone()),
            ("--ds-border".to_owned(), self.border.clone()),
            ("--ds-font-sans".to_owned(), self.font_sans.clone()),
            ("--ds-font-display".to_owned(), self.font_display.clone()),
            ("--ds-font-mono".to_owned(), self.font_mono.clone()),
            ("--ds-radius".to_owned(), self.radius.clone()),
        ])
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

/// Positively selects only the allowlisted design fields safe to pass to a model as
/// `designTokens`: the design name and the known token groups/keys. Unknown fields, rule notes,
/// identifiers and unrecognized token keys are dropped rather than forwarded.
#[must_use]
pub fn project_design_tokens(snapshot: Option<&Value>) -> Option<Value> {
    let root = snapshot?;
    let tokens = root
        .get("tokensJson")
        .or_else(|| root.get("tokens"))
        .unwrap_or(root);
    let mut projected = serde_json::Map::new();
    if let Some(name) = root.get("name").and_then(Value::as_str) {
        projected.insert("name".to_owned(), Value::String(name.to_owned()));
    }
    let mut token_groups = serde_json::Map::new();
    for (group, allowed) in KNOWN_GROUPS {
        let Some(values) = tokens.get(*group).and_then(Value::as_object) else {
            continue;
        };
        let mut filtered = serde_json::Map::new();
        for key in *allowed {
            if let Some(value) = values.get(*key).filter(|value| value.is_string()) {
                filtered.insert((*key).to_owned(), value.clone());
            }
        }
        if !filtered.is_empty() {
            token_groups.insert((*group).to_owned(), Value::Object(filtered));
        }
    }
    if !token_groups.is_empty() {
        projected.insert("tokensJson".to_owned(), Value::Object(token_groups));
    }
    (!projected.is_empty()).then_some(Value::Object(projected))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_keeps_only_allowlisted_fields_and_tokens() {
        let projected = project_design_tokens(Some(&json!({
            "id": "ds-secret-id",
            "name": "Acme Editorial",
            "rulesMarkdown": "SECRET_RULE",
            "extra": "SECRET_EXTRA",
            "tokensJson": {
                "color": {"primary": "#1d4ed8", "unknownKey": "SECRET_COLOR"},
                "typography": {"bodyFont": "Plus Jakarta Sans"},
                "hidden": {"token": "SECRET_GROUP"}
            }
        })))
        .unwrap_or(Value::Null);
        assert_eq!(
            projected.get("name").and_then(Value::as_str),
            Some("Acme Editorial")
        );
        assert_eq!(
            projected
                .pointer("/tokensJson/color/primary")
                .and_then(Value::as_str),
            Some("#1d4ed8")
        );
        let text = projected.to_string();
        for secret in ["SECRET", "ds-secret-id", "unknownKey", "hidden"] {
            assert!(!text.contains(secret), "leaked {secret}: {text}");
        }
    }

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
    fn paper_and_font_group_names_are_accepted_aliases() {
        let p = ResolvedDesignPalette::from_snapshot(Some(&json!({
            "color": { "paper": "#efe9dc" },
            "font": { "display": "Newsreader", "body": "Public Sans" }
        })));
        assert_eq!(p.bg, "#efe9dc", "color.paper names the background");
        assert!(
            p.font_display.starts_with("Newsreader,"),
            "font.display: {}",
            p.font_display
        );
        assert!(
            p.font_sans.starts_with("Public Sans,"),
            "font.body: {}",
            p.font_sans
        );

        let q = ResolvedDesignPalette::from_snapshot(Some(&json!({
            "typography": { "display": "Fraunces", "body": "Inter Tight" }
        })));
        assert!(
            q.font_display.starts_with("Fraunces,"),
            "typography.display: {}",
            q.font_display
        );
        assert!(
            q.font_sans.starts_with("Inter Tight,"),
            "typography.body: {}",
            q.font_sans
        );
    }

    #[test]
    fn theme_var_map_names_every_ds_variable() {
        let map = ResolvedDesignPalette::default().to_var_map();
        assert_eq!(map.get("--ds-accent").map(String::as_str), Some("#c2613a"));
        assert_eq!(map.get("--ds-bg").map(String::as_str), Some("#faf9f6"));
        assert!(map.contains_key("--ds-font-display"));
        assert!(map.contains_key("--ds-radius"));
        assert!(map.keys().all(|k| k.starts_with("--ds-")));
    }

    #[test]
    fn token_paths_nobody_reads_are_reported() {
        let warnings = unknown_token_paths(&json!({
            "color": { "paper": "#ffffff", "brandPink": "#ff00aa" },
            "typography": { "bodyFont": "Inter", "captionSize": "12px" },
            "font": { "display": "Newsreader" },
            "spacing": { "md": "8px" }
        }));
        assert!(
            warnings.iter().any(|w| w.contains("color.brandPink")),
            "{warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("typography.captionSize")),
            "{warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("spacing")),
            "{warnings:?}"
        );
        assert!(
            !warnings.iter().any(|w| w.contains("color.paper")),
            "{warnings:?}"
        );
        assert!(
            !warnings.iter().any(|w| w.contains("font.display")),
            "{warnings:?}"
        );

        let clean = unknown_token_paths(&json!({
            "color": { "primary": "#111111" },
            "typography": { "bodyFont": "Inter" }
        }));
        assert!(clean.is_empty(), "{clean:?}");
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
