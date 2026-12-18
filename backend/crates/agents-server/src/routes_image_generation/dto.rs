//! Wire DTOs for the image-generation routes.

use agents_runtime::image_generation::{ImageCapabilities, ImageSettings, ImageSettingsPatch};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageCapabilitiesDto {
    pub supports_text_to_image: bool,
    pub supports_reference_input: bool,
    pub max_references: u8,
    pub supports_transparent_background: bool,
    pub aspect_ratios: Vec<String>,
    pub size_tiers: Vec<String>,
    pub supports_seed: bool,
    pub supports_negative_prompt: bool,
    pub max_prompt_length: u32,
    #[serde(default)]
    pub min_width: Option<u32>,
    #[serde(default)]
    pub min_height: Option<u32>,
    #[serde(default)]
    pub max_width: Option<u32>,
    #[serde(default)]
    pub max_height: Option<u32>,
}

impl From<&ImageCapabilities> for ImageCapabilitiesDto {
    fn from(caps: &ImageCapabilities) -> Self {
        Self {
            supports_text_to_image: caps.supports_text_to_image,
            supports_reference_input: caps.supports_reference_input,
            max_references: caps.max_references,
            supports_transparent_background: caps.supports_transparent_background,
            aspect_ratios: caps.aspect_ratios.clone(),
            size_tiers: caps.size_tiers.clone(),
            supports_seed: caps.supports_seed,
            supports_negative_prompt: caps.supports_negative_prompt,
            max_prompt_length: caps.max_prompt_length,
            min_width: caps.min_width,
            min_height: caps.min_height,
            max_width: caps.max_width,
            max_height: caps.max_height,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageModelDto {
    pub key: String,
    pub display_name: String,
    pub strength_note: String,
    pub capabilities: ImageCapabilitiesDto,
    /// Relative cost tier (`low`, `medium`, `high`), never a raw price.
    pub cost_tier: String,
    pub is_default: bool,
    pub release_state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageModelListResponse {
    pub data: Vec<ImageModelDto>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminUpdateImageModelRequest {
    #[serde(default)]
    pub is_enabled: Option<bool>,
    #[serde(default)]
    pub is_default: Option<bool>,
    #[serde(default)]
    pub fallback_order: Option<i32>,
    #[serde(default)]
    pub per_job_credit_cap: Option<i64>,
    #[serde(default)]
    pub monthly_credit_cap: Option<i64>,
    #[serde(default)]
    pub default_settings: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminImageModelDto {
    pub key: String,
    pub is_enabled: bool,
    pub is_default: bool,
    pub fallback_order: Option<i32>,
    pub per_job_credit_cap: Option<i64>,
    pub monthly_credit_cap: Option<i64>,
    pub default_settings: Value,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreferencesUpdateRequest {
    #[serde(default)]
    pub default_image_model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreferencesResponse {
    pub default_image_model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageSettingsDto {
    #[serde(default)]
    pub size: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default)]
    pub seed: Option<i64>,
    #[serde(default)]
    pub negative_prompt: Option<String>,
}

impl ImageSettingsDto {
    #[must_use]
    pub fn as_patch(&self) -> ImageSettingsPatch {
        ImageSettingsPatch {
            size: self.size.clone().map(Some),
            background: self.background.clone().map(Some),
            seed: self.seed.map(Some),
            negative_prompt: self.negative_prompt.clone().map(Some),
        }
    }
}

impl From<&ImageSettings> for ImageSettingsDto {
    fn from(settings: &ImageSettings) -> Self {
        Self {
            size: Some(settings.size.clone()),
            background: Some(settings.background.clone()),
            seed: settings.seed,
            negative_prompt: settings.negative_prompt.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateImageGenerationRequest {
    pub proposal_id: Uuid,
    pub quote_id: Uuid,
    pub apply_on_success: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub settings: Option<ImageSettingsDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageJobErrorDto {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageGenerationDto {
    pub id: Uuid,
    pub status: String,
    pub retry_after_ms: Option<i64>,
    pub asset_id: Option<Uuid>,
    pub reserved_credits: i64,
    pub charged_credits: Option<i64>,
    pub error: Option<ImageJobErrorDto>,
}
