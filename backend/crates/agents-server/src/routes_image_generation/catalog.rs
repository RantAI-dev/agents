//! Server-owned image-model catalog queries and workspace settings.

use std::collections::BTreeMap;

use agents_db::TenantTx;
use agents_kernel::TenantId;
use agents_runtime::image_generation::{
    ImageCapabilities, ImageCatalogEntry, ImageCostTier, ImagePriceBasis, ImageRateRow,
    relative_cost_tiers,
};
use serde_json::Value;
use sqlx::types::Json;
use uuid::Uuid;

use crate::routes_workspace::common::internal;
use agents_kernel::ApiError;

#[derive(Debug, Clone)]
pub struct ResolvedModel {
    pub entry: ImageCatalogEntry,
    pub rate: ImageRateRow,
    pub is_default: bool,
    pub fallback_order: Option<i32>,
}

fn max_quote_credits_for(entry: &ImageCatalogEntry, rate: &ImageRateRow) -> i64 {
    let mut max = 0_i64;
    if entry.capabilities.size_tiers.is_empty() {
        return rate.basis.max_credits("1K");
    }
    for tier in &entry.capabilities.size_tiers {
        max = max.max(rate.basis.max_credits(tier));
    }
    max
}

impl ResolvedModel {
    #[must_use]
    pub fn max_quote_credits(&self) -> i64 {
        max_quote_credits_for(&self.entry, &self.rate)
    }
}

/// One catalog entry as seen by a workspace admin, including disabled entries.
#[derive(Debug, Clone)]
pub struct AdminResolvedModel {
    pub entry: ImageCatalogEntry,
    pub rate: ImageRateRow,
    pub workspace_enabled: bool,
    pub is_default: bool,
    pub fallback_order: Option<i32>,
}

impl AdminResolvedModel {
    #[must_use]
    pub fn max_quote_credits(&self) -> i64 {
        max_quote_credits_for(&self.entry, &self.rate)
    }
}

#[derive(Debug, Clone)]
pub struct WorkspaceImageSettings {
    pub per_job_credit_cap: Option<i64>,
    pub monthly_credit_cap: Option<i64>,
    pub default_settings_json: Value,
    pub fallback_order: Vec<String>,
}

impl Default for WorkspaceImageSettings {
    fn default() -> Self {
        Self {
            per_job_credit_cap: None,
            monthly_credit_cap: None,
            default_settings_json: Value::Object(serde_json::Map::new()),
            fallback_order: Vec::new(),
        }
    }
}

#[derive(sqlx::FromRow)]
struct ModelRow {
    key: String,
    model_revision: i32,
    display_name: String,
    strength_note: String,
    provider_family: String,
    adapter: String,
    capabilities_json: Json<Value>,
    model_price_basis: String,
    allows_user_references: bool,
    catalog_enabled: bool,
    release_state: String,
    rate_id: Uuid,
    rate_revision: i64,
    rate_price_basis: String,
    per_image_credits_json: Option<Json<Value>>,
    per_output_token_micro_credits: Option<i64>,
    worst_case_output_tokens: Option<i64>,
    is_placeholder: bool,
    note: String,
    is_default: bool,
    fallback_order: Option<i32>,
}

const MODEL_SELECT: &str = "SELECT m.key AS key, m.revision AS model_revision, \
    m.display_name AS display_name, m.strength_note AS strength_note, \
    m.provider_family AS provider_family, m.adapter AS adapter, \
    m.capabilities_json AS capabilities_json, m.price_basis AS model_price_basis, \
    m.allows_user_references AS allows_user_references, m.is_enabled AS catalog_enabled, \
    m.release_state AS release_state, r.id AS rate_id, r.revision AS rate_revision, \
    r.price_basis AS rate_price_basis, r.per_image_credits_json AS per_image_credits_json, \
    r.per_output_token_micro_credits AS per_output_token_micro_credits, \
    r.worst_case_output_tokens AS worst_case_output_tokens, \
    r.is_placeholder AS is_placeholder, r.note AS note, \
    s.is_default AS is_default, s.fallback_order AS fallback_order \
    FROM image_models m \
    JOIN image_model_workspace_settings s \
      ON s.model_key = m.key AND s.tenant_id = $1 AND s.is_enabled \
    JOIN LATERAL ( \
      SELECT id, revision, price_basis, per_image_credits_json, \
             per_output_token_micro_credits, worst_case_output_tokens, is_placeholder, note \
      FROM image_model_rates r WHERE r.model_key = m.key \
      ORDER BY r.revision DESC LIMIT 1 \
    ) r ON true \
    WHERE m.is_enabled";

#[derive(sqlx::FromRow)]
struct AdminModelRow {
    key: String,
    model_revision: i32,
    display_name: String,
    strength_note: String,
    provider_family: String,
    adapter: String,
    capabilities_json: Json<Value>,
    model_price_basis: String,
    allows_user_references: bool,
    catalog_enabled: bool,
    release_state: String,
    rate_id: Uuid,
    rate_revision: i64,
    rate_price_basis: String,
    per_image_credits_json: Option<Json<Value>>,
    per_output_token_micro_credits: Option<i64>,
    worst_case_output_tokens: Option<i64>,
    is_placeholder: bool,
    note: String,
    workspace_enabled: bool,
    workspace_is_default: bool,
    fallback_order: Option<i32>,
}

#[allow(
    clippy::too_many_arguments,
    reason = "one row's catalog entry and latest rate columns"
)]
fn parse_parts(
    key: String,
    model_revision: i32,
    display_name: String,
    strength_note: String,
    provider_family: String,
    adapter: &str,
    capabilities_json: Value,
    model_price_basis: String,
    allows_user_references: bool,
    catalog_enabled: bool,
    release_state: String,
    rate_id: Uuid,
    rate_revision: i64,
    rate_price_basis: String,
    per_image_credits_json: Option<Value>,
    per_output_token_micro_credits: Option<i64>,
    worst_case_output_tokens: Option<i64>,
    is_placeholder: bool,
    note: String,
) -> Option<(ImageCatalogEntry, ImageRateRow)> {
    let adapter = agents_runtime::image_generation::ImageAdapterKind::parse(adapter)?;
    let capabilities: ImageCapabilities = serde_json::from_value(capabilities_json).ok()?;
    let per_image_credits = per_image_credits_json
        .and_then(|json| serde_json::from_value::<BTreeMap<String, i64>>(json).ok());
    let basis = ImagePriceBasis {
        per_image_credits,
        per_output_token_micro_credits,
        worst_case_output_tokens: worst_case_output_tokens
            .and_then(|value| u64::try_from(value).ok()),
    };
    let entry = ImageCatalogEntry {
        key: key.clone(),
        revision: model_revision,
        display_name,
        strength_note,
        provider_family,
        adapter,
        capabilities,
        price_basis: model_price_basis,
        allows_user_references,
        is_enabled: catalog_enabled,
        release_state,
    };
    let rate = ImageRateRow {
        id: rate_id,
        model_key: key,
        revision: rate_revision,
        price_basis: rate_price_basis,
        basis,
        is_placeholder,
        note,
    };
    Some((entry, rate))
}

fn parse_model(row: ModelRow) -> Option<ResolvedModel> {
    let (entry, rate) = parse_parts(
        row.key,
        row.model_revision,
        row.display_name,
        row.strength_note,
        row.provider_family,
        &row.adapter,
        row.capabilities_json.0,
        row.model_price_basis,
        row.allows_user_references,
        row.catalog_enabled,
        row.release_state,
        row.rate_id,
        row.rate_revision,
        row.rate_price_basis,
        row.per_image_credits_json.map(|json| json.0),
        row.per_output_token_micro_credits,
        row.worst_case_output_tokens,
        row.is_placeholder,
        row.note,
    )?;
    Some(ResolvedModel {
        entry,
        rate,
        is_default: row.is_default,
        fallback_order: row.fallback_order,
    })
}

fn parse_admin_model(row: AdminModelRow) -> Option<AdminResolvedModel> {
    let (entry, rate) = parse_parts(
        row.key,
        row.model_revision,
        row.display_name,
        row.strength_note,
        row.provider_family,
        &row.adapter,
        row.capabilities_json.0,
        row.model_price_basis,
        row.allows_user_references,
        row.catalog_enabled,
        row.release_state,
        row.rate_id,
        row.rate_revision,
        row.rate_price_basis,
        row.per_image_credits_json.map(|json| json.0),
        row.per_output_token_micro_credits,
        row.worst_case_output_tokens,
        row.is_placeholder,
        row.note,
    )?;
    Some(AdminResolvedModel {
        entry,
        rate,
        workspace_enabled: row.workspace_enabled,
        is_default: row.workspace_is_default,
        fallback_order: row.fallback_order,
    })
}

/// Enabled models for one workspace ordered by default, fallback order and key.
///
/// # Errors
/// Returns an internal error when the catalog query fails.
pub async fn load_enabled_models(
    tx: &mut TenantTx<'_>,
    tenant: TenantId,
) -> Result<Vec<ResolvedModel>, ApiError> {
    let query = format!(
        "{MODEL_SELECT} ORDER BY s.is_default DESC, s.fallback_order ASC NULLS LAST, m.key ASC"
    );
    let rows = sqlx::query_as::<_, ModelRow>(&query)
        .bind(tenant.as_uuid())
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
    Ok(rows.into_iter().filter_map(parse_model).collect())
}

/// Every catalog entry, including disabled ones, with this workspace's settings.
///
/// # Errors
/// Returns an internal error when the admin catalog query fails.
pub async fn load_admin_models(
    tx: &mut TenantTx<'_>,
    tenant: TenantId,
) -> Result<Vec<AdminResolvedModel>, ApiError> {
    let rows = sqlx::query_as::<_, AdminModelRow>(
        "SELECT m.key AS key, m.revision AS model_revision, \
                m.display_name AS display_name, m.strength_note AS strength_note, \
                m.provider_family AS provider_family, m.adapter AS adapter, \
                m.capabilities_json AS capabilities_json, m.price_basis AS model_price_basis, \
                m.allows_user_references AS allows_user_references, m.is_enabled AS catalog_enabled, \
                m.release_state AS release_state, r.id AS rate_id, r.revision AS rate_revision, \
                r.price_basis AS rate_price_basis, r.per_image_credits_json AS per_image_credits_json, \
                r.per_output_token_micro_credits AS per_output_token_micro_credits, \
                r.worst_case_output_tokens AS worst_case_output_tokens, \
                r.is_placeholder AS is_placeholder, r.note AS note, \
                COALESCE(s.is_enabled, false) AS workspace_enabled, \
                COALESCE(s.is_default, false) AS workspace_is_default, \
                s.fallback_order AS fallback_order \
         FROM image_models m \
         JOIN LATERAL ( \
           SELECT id, revision, price_basis, per_image_credits_json, \
                  per_output_token_micro_credits, worst_case_output_tokens, is_placeholder, note \
           FROM image_model_rates r WHERE r.model_key = m.key \
           ORDER BY r.revision DESC LIMIT 1 \
         ) r ON true \
         LEFT JOIN image_model_workspace_settings s \
           ON s.model_key = m.key AND s.tenant_id = $1 \
         ORDER BY m.key ASC",
    )
    .bind(tenant.as_uuid())
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(rows.into_iter().filter_map(parse_admin_model).collect())
}

/// One enabled workspace model by catalog key.
///
/// # Errors
/// Returns an internal error when the catalog query fails.
pub async fn load_enabled_model(
    tx: &mut TenantTx<'_>,
    tenant: TenantId,
    key: &str,
) -> Result<Option<ResolvedModel>, ApiError> {
    let query = format!("{MODEL_SELECT} AND m.key = $2 LIMIT 1");
    let row = sqlx::query_as::<_, ModelRow>(&query)
        .bind(tenant.as_uuid())
        .bind(key)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
    Ok(row.and_then(parse_model))
}

/// # Errors
/// Returns an internal error when the settings query fails.
pub async fn load_workspace_settings(
    tx: &mut TenantTx<'_>,
    tenant: TenantId,
) -> Result<WorkspaceImageSettings, ApiError> {
    type SettingsRow = (Option<i64>, Option<i64>, Json<Value>, Json<Value>);
    let row: Option<SettingsRow> = sqlx::query_as(
        "SELECT per_job_credit_cap, monthly_credit_cap, default_settings_json, fallback_order_json \
         FROM image_generation_workspace_settings WHERE tenant_id = $1",
    )
    .bind(tenant.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(row.map_or_else(
        WorkspaceImageSettings::default,
        |(job, month, settings, fallback)| WorkspaceImageSettings {
            per_job_credit_cap: job,
            monthly_credit_cap: month,
            default_settings_json: if settings.0.is_null() {
                serde_json::json!({})
            } else {
                settings.0
            },
            fallback_order: serde_json::from_value::<Vec<String>>(fallback.0).unwrap_or_default(),
        },
    ))
}

/// # Errors
/// Returns an internal error when the existence query fails.
pub async fn has_enabled_models(tx: &mut TenantTx<'_>, tenant: TenantId) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM image_models m \
         JOIN image_model_workspace_settings s \
           ON s.model_key = m.key AND s.tenant_id = $1 AND s.is_enabled \
         WHERE m.is_enabled)",
    )
    .bind(tenant.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())
}

#[must_use]
pub fn cost_tiers(models: &[ResolvedModel]) -> BTreeMap<String, ImageCostTier> {
    let costs: Vec<(String, i64)> = models
        .iter()
        .map(|model| (model.entry.key.clone(), model.max_quote_credits()))
        .collect();
    relative_cost_tiers(&costs)
}
