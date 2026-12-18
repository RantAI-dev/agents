//! Image-generation catalog, settings, capabilities and quote arithmetic.
//!
//! Provider field names stay in the adapter; everything shared by the server, worker and tests
//! uses these normalized types.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

use super::ImageProviderError;

/// Quote lifetime for a proposed image generation (10 minutes).
pub const QUOTE_TTL_SECONDS: i64 = 600;
/// Reconciliation window after the first ambiguous dispatch (15 minutes).
pub const RECONCILE_DEADLINE_SECONDS: i64 = 900;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageAdapterKind {
    TokenhubSeedream,
    TokenhubHunyuan,
    TokenhubKling,
    OpenrouterChatCompletions,
}

impl ImageAdapterKind {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "tokenhub_seedream" => Some(Self::TokenhubSeedream),
            "tokenhub_hunyuan" => Some(Self::TokenhubHunyuan),
            "tokenhub_kling" => Some(Self::TokenhubKling),
            "openrouter_chat_completions" => Some(Self::OpenrouterChatCompletions),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TokenhubSeedream => "tokenhub_seedream",
            Self::TokenhubHunyuan => "tokenhub_hunyuan",
            Self::TokenhubKling => "tokenhub_kling",
            Self::OpenrouterChatCompletions => "openrouter_chat_completions",
        }
    }

    #[must_use]
    pub const fn is_async(self) -> bool {
        matches!(self, Self::TokenhubKling)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageCapabilities {
    #[serde(default)]
    pub supports_text_to_image: bool,
    #[serde(default)]
    pub supports_reference_input: bool,
    #[serde(default)]
    pub max_references: u8,
    #[serde(default)]
    pub supports_transparent_background: bool,
    #[serde(default)]
    pub aspect_ratios: Vec<String>,
    #[serde(default)]
    pub size_tiers: Vec<String>,
    #[serde(default)]
    pub supports_seed: bool,
    #[serde(default)]
    pub supports_negative_prompt: bool,
    #[serde(default)]
    pub max_prompt_length: u32,
    /// Optional pixel range when a provider declares one instead of size tiers.
    #[serde(default)]
    pub min_width: Option<u32>,
    #[serde(default)]
    pub min_height: Option<u32>,
    #[serde(default)]
    pub max_width: Option<u32>,
    #[serde(default)]
    pub max_height: Option<u32>,
}

impl ImageCapabilities {
    #[must_use]
    pub fn default_size_tier(&self) -> String {
        if self
            .size_tiers
            .iter()
            .any(|tier| tier.eq_ignore_ascii_case("2K"))
        {
            return "2K".to_owned();
        }
        self.size_tiers
            .first()
            .cloned()
            .unwrap_or_else(|| "1K".to_owned())
    }

    #[must_use]
    pub fn allowed_backgrounds(&self) -> Vec<&'static str> {
        if self.supports_transparent_background {
            vec!["opaque", "transparent"]
        } else {
            vec!["opaque"]
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageCatalogEntry {
    pub key: String,
    pub revision: i32,
    pub display_name: String,
    pub strength_note: String,
    pub provider_family: String,
    pub adapter: ImageAdapterKind,
    pub capabilities: ImageCapabilities,
    pub price_basis: String,
    pub allows_user_references: bool,
    pub is_enabled: bool,
    pub release_state: String,
}

impl ImageCatalogEntry {
    /// Provider model identifier with the routing provider prefix removed.
    #[must_use]
    pub fn provider_model(&self) -> String {
        self.key
            .split_once('/')
            .map_or_else(|| self.key.clone(), |(_, model)| model.to_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImagePriceBasis {
    #[serde(default)]
    pub per_image_credits: Option<BTreeMap<String, i64>>,
    #[serde(default)]
    pub per_output_token_micro_credits: Option<i64>,
    #[serde(default)]
    pub worst_case_output_tokens: Option<u64>,
}

impl ImagePriceBasis {
    #[must_use]
    pub fn max_credits(&self, size_tier: &str) -> i64 {
        if let Some(rates) = &self.per_image_credits {
            return rates.get(size_tier).copied().unwrap_or(0).max(0);
        }
        let Some(micro) = self.per_output_token_micro_credits else {
            return 0;
        };
        let Some(tokens) = self.worst_case_output_tokens else {
            return 0;
        };
        let numerator = i128::from(micro.max(0)) * i128::from(tokens);
        let credits = (numerator + 999_999) / 1_000_000;
        i64::try_from(credits).unwrap_or(i64::MAX).max(0)
    }

    /// Actual credits for reported usage, capped at the quoted maximum.
    #[must_use]
    pub fn settle_credits(
        &self,
        size_tier: &str,
        reported_output_tokens: Option<u64>,
        quoted_max: i64,
    ) -> i64 {
        let quoted = quoted_max.max(0);
        if self.per_image_credits.is_some() {
            // One output per approval. A completed image is one unit; the caller only settles
            // after verifying there is one usable image.
            return quoted;
        }
        let Some(micro) = self.per_output_token_micro_credits else {
            return 0;
        };
        let _ = size_tier;
        let tokens = reported_output_tokens
            .or(self.worst_case_output_tokens)
            .unwrap_or(0);
        let numerator = i128::from(micro.max(0)) * i128::from(tokens);
        let credits = (numerator + 999_999) / 1_000_000;
        i64::try_from(credits).unwrap_or(i64::MAX).clamp(0, quoted)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageRateRow {
    pub id: uuid::Uuid,
    pub model_key: String,
    pub revision: i64,
    pub price_basis: String,
    pub basis: ImagePriceBasis,
    pub is_placeholder: bool,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageSettings {
    pub size: String,
    pub background: String,
    #[serde(default)]
    pub seed: Option<i64>,
    #[serde(default)]
    pub negative_prompt: Option<String>,
}

fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// A sparse settings patch. Outer `None` means absent; `Some(None)` clears a value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageSettingsPatch {
    #[serde(default, deserialize_with = "double_option")]
    pub size: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub background: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub seed: Option<Option<i64>>,
    #[serde(default, deserialize_with = "double_option")]
    pub negative_prompt: Option<Option<String>>,
}

impl ImageSettingsPatch {
    #[must_use]
    pub fn overlay(&self, lower: &Self) -> Self {
        Self {
            size: self.size.clone().or_else(|| lower.size.clone()),
            background: self.background.clone().or_else(|| lower.background.clone()),
            seed: self.seed.or(lower.seed),
            negative_prompt: self
                .negative_prompt
                .clone()
                .or_else(|| lower.negative_prompt.clone()),
        }
    }
}

impl ImageSettings {
    #[must_use]
    pub fn as_patch(&self) -> ImageSettingsPatch {
        ImageSettingsPatch {
            size: Some(Some(self.size.clone())),
            background: Some(Some(self.background.clone())),
            seed: Some(self.seed),
            negative_prompt: Some(self.negative_prompt.clone()),
        }
    }

    #[must_use]
    pub fn apply_patch(&self, patch: &ImageSettingsPatch) -> Self {
        Self {
            size: patch
                .size
                .clone()
                .unwrap_or_else(|| Some(self.size.clone()))
                .unwrap_or_else(|| self.size.clone()),
            background: patch
                .background
                .clone()
                .unwrap_or_else(|| Some(self.background.clone()))
                .unwrap_or_else(|| self.background.clone()),
            seed: if patch.seed.is_some() {
                patch.seed.flatten()
            } else {
                self.seed
            },
            negative_prompt: if patch.negative_prompt.is_some() {
                patch.negative_prompt.clone().flatten()
            } else {
                self.negative_prompt.clone()
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsupportedSetting {
    pub field: &'static str,
    pub allowed: serde_json::Value,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SettingsValidationError {
    pub fields: Vec<UnsupportedSetting>,
}

impl SettingsValidationError {
    #[must_use]
    pub fn into_provider_error(self) -> ImageProviderError {
        ImageProviderError::invalid_request("unsupported_setting")
    }
}

/// Resolves a merged sparse patch against a model's declared capabilities.
///
/// # Errors
/// Returns every unsupported setting with its allowed values so the model can retry once.
pub fn resolve_settings(
    caps: &ImageCapabilities,
    patch: &ImageSettingsPatch,
) -> Result<ImageSettings, SettingsValidationError> {
    let mut errors = Vec::new();
    let size = match patch.size.clone().flatten() {
        Some(size) => {
            if caps
                .size_tiers
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(&size))
            {
                canonical_tier(&caps.size_tiers, &size).unwrap_or(size)
            } else {
                errors.push(UnsupportedSetting {
                    field: "size",
                    allowed: serde_json::json!(caps.size_tiers),
                    message: "The selected size is not supported by this model.".to_owned(),
                });
                caps.default_size_tier()
            }
        }
        None => caps.default_size_tier(),
    };
    let allowed_backgrounds = caps.allowed_backgrounds();
    let background = match patch.background.clone().flatten() {
        Some(value) => {
            let lower = value.to_ascii_lowercase();
            if allowed_backgrounds.contains(&lower.as_str()) {
                lower
            } else {
                errors.push(UnsupportedSetting {
                    field: "background",
                    allowed: serde_json::json!(allowed_backgrounds),
                    message: "The selected background is not supported by this model.".to_owned(),
                });
                "opaque".to_owned()
            }
        }
        None => "opaque".to_owned(),
    };
    let seed = match patch.seed.flatten() {
        Some(seed) => {
            if caps.supports_seed && seed >= 0 {
                Some(seed)
            } else {
                errors.push(UnsupportedSetting {
                    field: "seed",
                    allowed: if caps.supports_seed {
                        serde_json::json!([0, null])
                    } else {
                        serde_json::json!([null])
                    },
                    message: "This model does not accept that seed value.".to_owned(),
                });
                None
            }
        }
        None => None,
    };
    let negative_prompt = match patch.negative_prompt.clone().flatten() {
        Some(text) if text.trim().is_empty() => None,
        Some(text) => {
            if caps.supports_negative_prompt && text.chars().count() <= 2000 {
                Some(text)
            } else {
                errors.push(UnsupportedSetting {
                    field: "negativePrompt",
                    allowed: serde_json::json!([null]),
                    message: "This model does not accept a negative prompt.".to_owned(),
                });
                None
            }
        }
        None => None,
    };
    if !errors.is_empty() {
        return Err(SettingsValidationError { fields: errors });
    }
    Ok(ImageSettings {
        size,
        background,
        seed,
        negative_prompt,
    })
}

fn canonical_tier(tiers: &[String], value: &str) -> Option<String> {
    tiers
        .iter()
        .find(|tier| tier.eq_ignore_ascii_case(value))
        .cloned()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageGenerationRequestSpec {
    pub purpose: String,
    pub prompt: String,
    pub aspect_ratio: String,
    #[serde(default)]
    pub placement: Option<String>,
    #[serde(default)]
    pub reference_handles: Vec<String>,
    pub model_key: String,
    pub settings: ImageSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageQuote {
    pub max_credits: i64,
    pub rate_id: uuid::Uuid,
    pub rate_revision: i64,
    pub price_basis: String,
    pub basis: ImagePriceBasis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageQuoteCalculation {
    pub canonical_request: serde_json::Value,
    pub quote: ImageQuote,
}

/// Validates a normalized request against the catalog and computes the maximum integer credits.
///
/// # Errors
/// Returns `SettingsValidationError` for unsupported ratios, oversized prompts or reference abuse.
pub fn validate_and_quote(
    entry: &ImageCatalogEntry,
    rate: &ImageRateRow,
    spec: &ImageGenerationRequestSpec,
) -> Result<ImageQuoteCalculation, SettingsValidationError> {
    let mut errors = Vec::new();
    let prompt = spec.prompt.trim();
    if prompt.is_empty() {
        errors.push(UnsupportedSetting {
            field: "prompt",
            allowed: serde_json::json!({"minLength": 1, "maxLength": entry.capabilities.max_prompt_length}),
            message: "The prompt cannot be empty.".to_owned(),
        });
    } else if prompt.chars().count()
        > usize::try_from(entry.capabilities.max_prompt_length).unwrap_or(usize::MAX)
    {
        errors.push(UnsupportedSetting {
            field: "prompt",
            allowed: serde_json::json!({"maxLength": entry.capabilities.max_prompt_length}),
            message: "The prompt is longer than this model accepts.".to_owned(),
        });
    }
    if !entry
        .capabilities
        .aspect_ratios
        .iter()
        .any(|ratio| ratio == &spec.aspect_ratio)
    {
        errors.push(UnsupportedSetting {
            field: "aspectRatio",
            allowed: serde_json::json!(entry.capabilities.aspect_ratios),
            message: "The selected aspect ratio is not supported by this model.".to_owned(),
        });
    }
    if !entry.capabilities.supports_text_to_image && spec.reference_handles.is_empty() {
        errors.push(UnsupportedSetting {
            field: "referenceHandles",
            allowed: serde_json::json!({"minItems": 1, "maxItems": entry.capabilities.max_references}),
            message: "This model requires a reference image.".to_owned(),
        });
    }
    let max_refs = usize::from(entry.capabilities.max_references);
    if !spec.reference_handles.is_empty() {
        if !entry.capabilities.supports_reference_input
            || !entry.allows_user_references
            || spec.reference_handles.len() > max_refs
        {
            errors.push(UnsupportedSetting {
                field: "referenceHandles",
                allowed: serde_json::json!({"maxItems": max_refs, "allowed": entry.capabilities.supports_reference_input && entry.allows_user_references}),
                message: "This model cannot accept those reference images.".to_owned(),
            });
        }
        if spec
            .reference_handles
            .iter()
            .any(|handle| !valid_reference_handle(handle))
        {
            errors.push(UnsupportedSetting {
                field: "referenceHandles",
                allowed: serde_json::json!({"pattern": "^asset:a[1-9][0-9]{0,5}$"}),
                message: "Reference handles must be turn-local asset handles.".to_owned(),
            });
        }
    }
    if let Some(placement) = &spec.placement
        && placement.chars().count() > 200
    {
        errors.push(UnsupportedSetting {
            field: "placement",
            allowed: serde_json::json!({"maxLength": 200}),
            message: "The placement note is too long.".to_owned(),
        });
    }
    if !errors.is_empty() {
        return Err(SettingsValidationError { fields: errors });
    }
    let max_credits = rate.basis.max_credits(&spec.settings.size);
    if max_credits <= 0 {
        return Err(SettingsValidationError {
            fields: vec![UnsupportedSetting {
                field: "model",
                allowed: serde_json::json!([]),
                message: "This model has no usable rate for the selected size.".to_owned(),
            }],
        });
    }
    let canonical_request = serde_json::to_value(spec).map_err(|_| SettingsValidationError {
        fields: vec![UnsupportedSetting {
            field: "request",
            allowed: serde_json::json!({}),
            message: "The request could not be quoted.".to_owned(),
        }],
    })?;
    Ok(ImageQuoteCalculation {
        canonical_request,
        quote: ImageQuote {
            max_credits,
            rate_id: rate.id,
            rate_revision: rate.revision,
            price_basis: rate.price_basis.clone(),
            basis: rate.basis.clone(),
        },
    })
}

#[must_use]
pub fn valid_reference_handle(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("asset:a") else {
        return false;
    };
    if rest.is_empty() || rest.len() > 6 || rest.starts_with('0') {
        return false;
    }
    rest.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageCostTier {
    Low,
    Medium,
    High,
}

impl ImageCostTier {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// Relative cost tiers among the models visible to one workspace.
#[must_use]
pub fn relative_cost_tiers(costs: &[(String, i64)]) -> BTreeMap<String, ImageCostTier> {
    let mut sorted: Vec<i64> = costs.iter().map(|(_, cost)| *cost).collect();
    sorted.sort_unstable();
    let count = sorted.len();
    let mut out = BTreeMap::new();
    for (key, cost) in costs {
        let tier = if count <= 2 {
            if *cost <= sorted.first().copied().unwrap_or(0) {
                ImageCostTier::Low
            } else {
                ImageCostTier::High
            }
        } else {
            let rank = sorted.iter().position(|value| value == cost).unwrap_or(0);
            let third = (count / 3).max(1);
            if rank < third {
                ImageCostTier::Low
            } else if rank < third.saturating_mul(2) {
                ImageCostTier::Medium
            } else {
                ImageCostTier::High
            }
        };
        out.insert(key.clone(), tier);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps() -> ImageCapabilities {
        ImageCapabilities {
            supports_text_to_image: true,
            supports_reference_input: false,
            max_references: 0,
            supports_transparent_background: false,
            aspect_ratios: vec!["1:1".to_owned(), "16:9".to_owned()],
            size_tiers: vec!["1K".to_owned(), "2K".to_owned()],
            supports_seed: true,
            supports_negative_prompt: false,
            max_prompt_length: 100,
            min_width: None,
            min_height: None,
            max_width: None,
            max_height: None,
        }
    }

    #[test]
    fn settings_validation_returns_allowed_values_for_every_unsupported_field() {
        let patch = ImageSettingsPatch {
            background: Some(Some("transparent".to_owned())),
            negative_prompt: Some(Some("blurry".to_owned())),
            size: Some(Some("4K".to_owned())),
            ..ImageSettingsPatch::default()
        };
        let err = resolve_settings(&caps(), &patch).err().unwrap_or_default();
        assert_eq!(err.fields.len(), 3);
        assert!(
            err.fields.iter().any(|field| field.field == "background"
                && field.allowed == serde_json::json!(["opaque"]))
        );
        assert!(
            err.fields
                .iter()
                .any(|field| field.field == "size"
                    && field.allowed == serde_json::json!(["1K", "2K"]))
        );
    }

    #[test]
    fn token_price_settlement_is_capped_at_the_quote() {
        let basis = ImagePriceBasis {
            per_image_credits: None,
            per_output_token_micro_credits: Some(2000),
            worst_case_output_tokens: Some(4096),
        };
        assert_eq!(basis.max_credits("2K"), 9);
        assert_eq!(basis.settle_credits("2K", Some(1000), 9), 2);
        assert_eq!(basis.settle_credits("2K", Some(99_999), 9), 9);
    }
}
