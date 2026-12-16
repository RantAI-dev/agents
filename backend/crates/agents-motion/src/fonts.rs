//! Packaged font faces and hash verification (§7.3).

use sha2::{Digest, Sha256};

use crate::error::EngineError;

/// Expected manifest embedded with the crate.
pub const FONTS_JSON: &str = include_str!("../fonts/fonts.json");

#[derive(Debug, Clone)]
pub(crate) struct FaceData {
    pub token: &'static str,
    pub family: &'static str,
    pub data: Vec<u8>,
}

/// The three packaged variable faces, verified against `fonts.json`.
#[derive(Debug, Clone)]
pub struct Fonts {
    pub(crate) faces: Vec<FaceData>,
}

struct ExpectedFace {
    token: &'static str,
    file: &'static str,
    family: &'static str,
    sha256: String,
}

fn expected_faces() -> Result<Vec<ExpectedFace>, EngineError> {
    let value: serde_json::Value =
        serde_json::from_str(FONTS_JSON).map_err(|_| EngineError::new("font_unavailable"))?;
    let list = value
        .get("faces")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| EngineError::new("font_unavailable"))?;
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let token = item
            .get("token")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| EngineError::new("font_unavailable"))?;
        let file = item
            .get("file")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| EngineError::new("font_unavailable"))?;
        let sha256 = item
            .get("sha256")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| EngineError::new("font_unavailable"))?;
        let family = match token {
            "brand-sans" => "Geist",
            "brand-serif" => "Source Serif 4",
            "brand-mono" => "Geist Mono",
            _ => return Err(EngineError::new("font_unavailable")),
        };
        out.push(ExpectedFace {
            token: match token {
                "brand-sans" => "brand-sans",
                "brand-serif" => "brand-serif",
                "brand-mono" => "brand-mono",
                _ => return Err(EngineError::new("font_unavailable")),
            },
            file: match file {
                "Geist.ttf" => "Geist.ttf",
                "SourceSerif4.ttf" => "SourceSerif4.ttf",
                "GeistMono.ttf" => "GeistMono.ttf",
                _ => return Err(EngineError::new("font_unavailable")),
            },
            family,
            sha256: if sha256.is_empty() {
                return Err(EngineError::new("font_unavailable"));
            } else {
                sha256.to_owned()
            },
        });
    }
    if out.len() != 3 {
        return Err(EngineError::new("font_unavailable"));
    }
    Ok(out)
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

/// SHA-256 of the packaged `fonts.json` manifest (hex).
#[must_use]
pub fn font_manifest_hash() -> String {
    sha256_hex(FONTS_JSON.as_bytes())
}

impl Fonts {
    /// Load the packaged faces compiled into a native build.
    #[cfg(feature = "embedded-fonts")]
    #[must_use]
    pub fn packaged() -> Self {
        let payloads: [(&str, &str, &[u8]); 3] = [
            (
                "brand-sans",
                "Geist.ttf",
                include_bytes!("../fonts/Geist.ttf"),
            ),
            (
                "brand-serif",
                "SourceSerif4.ttf",
                include_bytes!("../fonts/SourceSerif4.ttf"),
            ),
            (
                "brand-mono",
                "GeistMono.ttf",
                include_bytes!("../fonts/GeistMono.ttf"),
            ),
        ];
        let expected = expected_faces().unwrap_or_default();
        let mut faces = Vec::with_capacity(3);
        for exp in expected {
            if let Some((_, _, data)) = payloads.iter().find(|(token, _, _)| *token == exp.token) {
                faces.push(FaceData {
                    token: exp.token,
                    family: exp.family,
                    data: data.to_vec(),
                });
            }
        }
        Self { faces }
    }

    /// Verify and load the three packaged faces supplied by the caller.
    ///
    /// # Errors
    /// Returns `font_unavailable` when any expected face is missing or its SHA-256 differs.
    pub fn from_files(files: &[(&str, &[u8])]) -> Result<Self, EngineError> {
        let expected = expected_faces()?;
        let mut faces = Vec::with_capacity(expected.len());
        for exp in &expected {
            let mut found: Option<&[u8]> = None;
            for (name, bytes) in files {
                if *name == exp.token || *name == exp.file {
                    if found.is_some() {
                        return Err(EngineError::new("font_unavailable"));
                    }
                    found = Some(bytes);
                }
            }
            let Some(data) = found else {
                return Err(EngineError::new("font_unavailable"));
            };
            if sha256_hex(data) != exp.sha256 {
                return Err(EngineError::new("font_unavailable"));
            }
            faces.push(FaceData {
                token: exp.token,
                family: exp.family,
                data: data.to_vec(),
            });
        }
        // Reject unknown names so no extra face can enter the system.
        for (name, _) in files {
            if !expected
                .iter()
                .any(|exp| *name == exp.token || *name == exp.file)
            {
                return Err(EngineError::new("font_unavailable"));
            }
        }
        Ok(Self { faces })
    }
}
