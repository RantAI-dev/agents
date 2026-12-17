//! Prism list/detail row projection and its DTO mapping.

use agents_kernel::format_iso_utc;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::dto::PrismDto;

#[derive(sqlx::FromRow)]
pub(super) struct PrismRow {
    pub(super) id: Uuid,
    pub(super) owner_user_id: Uuid,
    pub(super) kind: String,
    pub(super) title: String,
    pub(super) latest_version: i32,
    pub(super) created_at: DateTime<Utc>,
    pub(super) updated_at: DateTime<Utc>,
    pub(super) design_system_id: Option<Uuid>,
    pub(super) current_version: Option<i32>,
    pub(super) validation_status: Option<String>,
    pub(super) validation_diagnostics: Option<String>,
    pub(super) validation_checked_at: Option<DateTime<Utc>>,
    pub(super) repair_status: Option<String>,
}

pub(super) fn prism_dto_from_row(row: PrismRow, viewer: Uuid) -> PrismDto {
    PrismDto {
        id: row.id,
        kind: row.kind,
        title: row.title,
        latest_version: row.latest_version,
        published_version: row.current_version,
        created_at: format_iso_utc(row.created_at),
        updated_at: Some(format_iso_utc(row.updated_at)),
        design_system_id: row.design_system_id,
        owned_by_me: row.owner_user_id == viewer,
        current_version: row.current_version,
        validation_status: super::prism_validate::effective_status(
            row.validation_status.as_deref(),
            row.validation_checked_at,
            Utc::now(),
        )
        .to_owned(),
        validation_diagnostics: super::prism_validate::parse_diagnostics(
            row.validation_diagnostics.as_deref(),
        ),
        repair_status: row.repair_status,
    }
}
