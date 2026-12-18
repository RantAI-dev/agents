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
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminImageModelDto {
    pub key: String,
    pub is_enabled: bool,
    pub is_default: bool,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminImageGenerationSettingsUpdateRequest {
    /// `None` keeps the stored cap; an explicit `null` clears it (no cap).
    #[serde(default, with = "crate::routes_workspace::common::double_option")]
    pub per_job_credit_cap: Option<Option<i64>>,
    /// `None` keeps the stored cap; an explicit `null` clears it (no cap).
    #[serde(default, with = "crate::routes_workspace::common::double_option")]
    pub monthly_credit_cap: Option<Option<i64>>,
    /// `None` keeps stored settings; an explicit `null` resets them to `{}`.
    #[serde(default, with = "crate::routes_workspace::common::double_option")]
    pub default_settings: Option<Option<Value>>,
    /// Ordered workspace fallback keys; `null` or `[]` clears the order.
    #[serde(default, with = "crate::routes_workspace::common::double_option")]
    pub fallback_order: Option<Option<Vec<String>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminImageGenerationSettingsDto {
    pub per_job_credit_cap: Option<i64>,
    pub monthly_credit_cap: Option<i64>,
    pub default_settings: Value,
    pub fallback_order: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeclineReason {
    UseExisting,
    Skip,
}

impl DeclineReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UseExisting => "use_existing",
            Self::Skip => "skip",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclineImageGenerationRequest {
    pub reason: DeclineReason,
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
    pub proposal_id: Uuid,
    pub status: String,
    /// Display phase derived from `status` and the provider state:
    /// `queued | generating | finalizing | done`.
    pub phase: String,
    pub retry_after_ms: Option<i64>,
    pub asset_id: Option<Uuid>,
    /// Owner-only route that serves the generated bytes; absent until an asset exists.
    pub asset_thumbnail_url: Option<String>,
    pub reserved_credits: i64,
    pub charged_credits: Option<i64>,
    pub error: Option<ImageJobErrorDto>,
}

impl ImageGenerationDto {
    #[must_use]
    pub fn asset_thumbnail_url(job_id: Uuid, asset_id: Option<Uuid>) -> Option<String> {
        asset_id.map(|_| format!("/v1/image-generations/{job_id}/output"))
    }

    #[must_use]
    pub fn phase(status: &str, provider_state: &str) -> String {
        let phase = match status {
            "queued" => "queued",
            "running" if provider_state == "completed" => "finalizing",
            "running" => "generating",
            _ => "done",
        };
        phase.to_owned()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageProposalDto {
    pub proposal_id: Uuid,
    pub quote_id: Uuid,
    pub quote_expires_at: String,
    pub prompt: String,
    pub purpose: String,
    pub placement: Option<String>,
    pub aspect_ratio: String,
    /// Catalog key, for example `tokenhub/seedream-image-v5.5`.
    pub model: String,
    pub settings: ImageSettingsDto,
    pub max_credits: i64,
    /// `proposed`, `approved`, `declined` or `expired`.
    pub status: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequoteImageGenerationRequest {
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub aspect_ratio: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// Sparse settings patch; unknown keys are rejected as `unknown_setting`.
    #[serde(default)]
    pub settings: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequoteImageGenerationResponse {
    pub quote_id: Uuid,
    pub max_credits: i64,
    pub expires_at: String,
    pub model: String,
    pub settings: ImageSettingsDto,
    pub prompt: String,
    pub aspect_ratio: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminImageCatalogEntryDto {
    pub key: String,
    pub display_name: String,
    pub strength_note: String,
    pub capabilities: ImageCapabilitiesDto,
    pub cost_tier: String,
    /// Global catalog flag; a disabled catalog entry never reaches users or tools.
    pub is_enabled: bool,
    /// Workspace flag for this tenant.
    pub enabled: bool,
    pub is_default: bool,
    pub fallback_order: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdminImageCatalogResponse {
    pub data: Vec<AdminImageCatalogEntryDto>,
    pub per_job_credit_cap: Option<i64>,
    pub monthly_credit_cap: Option<i64>,
    pub default_settings: Value,
}
