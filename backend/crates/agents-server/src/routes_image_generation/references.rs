//! Turn-local `asset:aN` reference resolution for `generate_image` proposals and admission.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::ApiError;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::routes_assets::turn::resolve_turn_asset_for_chat;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedReference {
    pub handle: String,
    pub asset_id: Uuid,
    pub rendition_id: Uuid,
    pub digest: String,
    pub mime: String,
}

/// Resolves each handle against the actor's live chat turn assets, preserving request order.
///
/// The handler validates capabilities and the model data policy (`allows_user_references`)
/// before this runs, so catalog-denied references never reach asset resolution.
///
/// # Errors
/// Returns the asset resolver's typed API error for an unknown, foreign, reference-only,
/// still-processing or oversized asset.
pub(crate) async fn resolve_generation_references(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    chat_id: Uuid,
    handles: &[String],
) -> Result<Vec<ResolvedReference>, ApiError> {
    let mut resolved = Vec::with_capacity(handles.len());
    for handle in handles {
        let asset = resolve_turn_asset_for_chat(tx, principal, chat_id, handle).await?;
        resolved.push(ResolvedReference {
            handle: asset.handle,
            asset_id: asset.asset_id,
            rendition_id: asset.rendition_id,
            digest: asset.digest,
            mime: asset.mime,
        });
    }
    Ok(resolved)
}

#[must_use]
pub(crate) fn references_json(references: &[ResolvedReference]) -> Value {
    Value::Array(
        references
            .iter()
            .map(|reference| {
                json!({
                    "handle": reference.handle,
                    "assetId": reference.asset_id,
                    "renditionId": reference.rendition_id,
                    "digest": reference.digest,
                    "mime": reference.mime,
                })
            })
            .collect(),
    )
}
