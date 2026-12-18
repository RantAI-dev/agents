//! Wire types for the shared asset service (spec §7).

use agents_kernel::{ApiError, ErrorCode, FieldError};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

pub const ASSET_ROLES: [&str; 8] = [
    "logo",
    "screenshot",
    "photo",
    "illustration",
    "icon",
    "background",
    "reference",
    "other",
];

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetDto {
    pub id: Uuid,
    pub label: String,
    pub role: String,
    /// One of `chat`, `project` or `generated`.
    pub origin: String,
    /// One of `pending`, `ready`, `failed` or `revoked`.
    pub status: String,
    pub mime_type: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub byte_size: Option<i64>,
    pub sha256: Option<String>,
    /// One of `place` or `reference_only` for the scope requested, when known.
    pub allowed_use: Option<String>,
    pub failure_code: Option<String>,
    pub thumbnail_url: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetPage {
    pub data: Vec<AssetDto>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetListQuery {
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateAssetRequest {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetSelection {
    pub asset_id: Uuid,
    #[serde(rename = "use")]
    pub use_kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromoteAssetRequest {
    pub asset_id: Uuid,
    /// Echoes the `confirmToken` from the `409 approval_required` response that showed the
    /// destination project's audience.
    #[serde(default)]
    pub confirm_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RevokeAssetRequest {
    /// Echoes the `confirmToken` from the `409 approval_required` response that showed the
    /// revocation impact.
    #[serde(default)]
    pub confirm_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoveProjectAssetRequest {
    /// Echoes the `confirmToken` from the `409 approval_required` response that showed the
    /// removal impact. Sent in the `DELETE` JSON body, matching the other confirmation routes.
    #[serde(default)]
    pub confirm_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetUsagePrismDto {
    pub prism_id: Uuid,
    pub title: String,
    pub versions: Vec<i32>,
    pub latest_version: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetUsageDto {
    pub asset_id: Uuid,
    pub status: String,
    pub chat_bindings: i64,
    pub project_bindings: i64,
    pub version_pins: i64,
    pub affected_prisms: Vec<AssetUsagePrismDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismVersionAssetDto {
    pub handle: String,
    pub asset_id: Option<Uuid>,
    pub label: String,
    pub role: String,
    pub origin: String,
    pub mime_type: String,
    pub width: i32,
    pub height: i32,
    pub digest: String,
    pub allowed_use: String,
    pub placement: serde_json::Value,
    pub is_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrismVersionAssetPage {
    pub data: Vec<PrismVersionAssetDto>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetCatalogEntry {
    pub key: String,
    pub label: String,
    pub family: String,
    pub aliases: Vec<String>,
    pub tags: Vec<String>,
    pub renderers: Vec<String>,
    pub color_options: Vec<String>,
    pub size_options: Vec<String>,
    pub source_revision: String,
    pub digest: String,
    pub license: String,
    pub attribution: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetCatalogPage {
    pub data: Vec<AssetCatalogEntry>,
    pub next_cursor: Option<String>,
}

pub fn page_limit(raw: Option<i64>) -> Result<i64, ApiError> {
    match raw {
        None => Ok(24),
        Some(value) if value < 1 => Err(ApiError::invalid(vec![FieldError::new(
            "limit",
            "out_of_range",
            "Must be between 1 and 100.",
        )])),
        Some(value) => Ok(value.min(100)),
    }
}

pub fn validate_role(role: &str) -> Result<(), ApiError> {
    if ASSET_ROLES.contains(&role) {
        Ok(())
    } else {
        Err(ApiError::invalid(vec![FieldError::new(
            "role",
            "invalid_value",
            "Role must be a supported asset role.",
        )]))
    }
}

pub fn validate_label(label: &str) -> Result<String, ApiError> {
    let trimmed = label.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 120 || trimmed.chars().any(char::is_control)
    {
        return Err(ApiError::invalid(vec![FieldError::new(
            "label",
            "invalid_value",
            "Label must be 1 to 120 characters without control characters.",
        )]));
    }
    Ok(trimmed.to_owned())
}

pub fn invalid_selection(index: usize, code: &'static str, message: &'static str) -> ApiError {
    ApiError::invalid(vec![FieldError::new(
        format!("/assetSelections/{index}"),
        code,
        message,
    )])
}

pub fn internal() -> ApiError {
    ApiError::new(ErrorCode::Internal)
}
