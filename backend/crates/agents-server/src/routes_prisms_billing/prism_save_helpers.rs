//! Design/language helpers shared by Prism creation, versioning and answer saves.

use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode, FieldError};
use agents_mcp::jcs::sha256_hex;
use agents_prism::{ManifestFileEntry, PrismKind};
use agents_sandbox::CodeLanguage;
use serde_json::Value;
use uuid::Uuid;

use super::prism_save::{ArtifactSaveBase, content_type_for, language_from_entry};
use super::prism_sync::resolve_design_snapshot;

/// Replaces any caller-supplied metadata for the entry file with the size and digest derived
/// from the source text that is actually stored.
pub(crate) fn set_entry_file_metadata(
    kind: PrismKind,
    entry_file: &str,
    content: &str,
    files: &mut Vec<ManifestFileEntry>,
) {
    files.retain(|entry| entry.path != entry_file);
    files.push(ManifestFileEntry {
        path: entry_file.to_owned(),
        content_type: content_type_for(kind).to_owned(),
        size_bytes: u64::try_from(content.len()).unwrap_or_default(),
        sha256_hex: sha256_hex(content),
    });
}

/// Refuses a script language that disagrees with the entry file's extension.
pub(crate) fn check_language_conflict(
    entry_file: &str,
    language: Option<CodeLanguage>,
) -> Result<(), ApiError> {
    let Some(language) = language else {
        return Ok(());
    };
    let Some(by_entry) = language_from_entry(entry_file) else {
        return Ok(());
    };
    if language != by_entry {
        return Err(ApiError::invalid(vec![FieldError::new(
            "/language",
            "conflict",
            "Script language does not match the entry file extension.",
        )]));
    }
    Ok(())
}

pub(super) async fn design_for_base(
    tx: &mut TenantTx<'_>,
    base: &ArtifactSaveBase,
) -> Result<(Option<Uuid>, Option<Value>), ApiError> {
    match base.design_system_id {
        None => Ok((None, None)),
        Some(id) if base.refresh_design => resolve_design_snapshot(tx, Some(id)).await,
        Some(id) => {
            if let Some(snapshot) = &base.design_snapshot {
                Ok((Some(id), Some(snapshot.clone())))
            } else {
                resolve_design_snapshot(tx, Some(id)).await
            }
        }
    }
}

/// The design a new version of an existing Prism pins. A text-only edit keeps the head's
/// snapshot; a different design system, or an explicit refresh, resolves fresh.
pub(super) async fn effective_design_for_version(
    tx: &mut TenantTx<'_>,
    base: &ArtifactSaveBase,
    prism_design_system_id: Option<Uuid>,
    head_snapshot: Option<Value>,
) -> Result<(Option<Uuid>, Option<Value>), ApiError> {
    let target = match base.design_system_id {
        Some(id) => Some(id),
        None if base.refresh_design => prism_design_system_id,
        None => None,
    };
    let Some(target_id) = target else {
        return Ok((None, head_snapshot));
    };
    if prism_design_system_id == Some(target_id) && !base.refresh_design {
        return Ok((Some(target_id), head_snapshot));
    }
    if !base.refresh_design
        && base.design_system_id == Some(target_id)
        && let Some(snapshot) = &base.design_snapshot
    {
        return Ok((Some(target_id), Some(snapshot.clone())));
    }
    let (_, snapshot) = resolve_design_snapshot(tx, Some(target_id)).await?;
    Ok((Some(target_id), snapshot))
}

pub(super) fn is_known_prism(base: &ArtifactSaveBase, prism_id: Uuid) -> bool {
    match &base.known_prisms {
        None => true,
        Some(known) => known.iter().any(|entry| entry.prism_id == prism_id),
    }
}

pub(super) fn known_head_for(base: &ArtifactSaveBase, prism_id: Uuid) -> Option<i32> {
    let from_list = base
        .known_prisms
        .as_ref()
        .and_then(|known| known.iter().find(|entry| entry.prism_id == prism_id))
        .and_then(|entry| entry.head_version);
    from_list.or_else(|| {
        (base.known_prism_id == Some(prism_id))
            .then_some(base.expected_head)
            .flatten()
    })
}

/// Serialises one save path with the occurrence or binding it changes.
pub(super) async fn advisory_lock(tx: &mut TenantTx<'_>, key: &str) -> Result<(), ApiError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(key)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(())
}
