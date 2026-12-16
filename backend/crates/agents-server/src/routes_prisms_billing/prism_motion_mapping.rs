//! Post-commit version mapping of open Motion comment threads (§5): one placement per root and
//! destination version, inserted idempotently without ever replacing an existing revision.

use std::collections::BTreeMap;

use agents_kernel::{ErrorCode, TenantId};
use agents_prism::motion_mapping::map_motion_anchor;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;

fn internal() -> agents_kernel::ApiError {
    agents_kernel::ApiError::new(ErrorCode::Internal)
}

/// Creates missing placements on `version` for every open motion root of an earlier version.
/// Existing placements (including a newer manual re-pin) are left untouched.
pub(crate) async fn map_motion_placements(
    state: &AppState,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<(), agents_kernel::ApiError> {
    let Some(pool) = state.db.as_ref() else {
        return Ok(());
    };
    let tenant_id = TenantId::from_uuid(tenant);
    type RootRow = (Uuid, i32, Value, String);
    let (target_body, root_rows): (String, Vec<RootRow>) = {
        let mut tx = pool
            .begin_tenant(tenant_id, None)
            .await
            .map_err(|_| internal())?;
        let target: Option<(String, String)> = sqlx::query_as(
            "SELECT p.kind, v.body_content \
             FROM prisms p \
             JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
               AND v.version = $3 \
             WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
        )
        .bind(tenant)
        .bind(prism_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((kind, target_body)) = target else {
            tx.commit().await.map_err(|_| internal())?;
            return Ok(());
        };
        if kind != "motion" {
            tx.commit().await.map_err(|_| internal())?;
            return Ok(());
        }
        let rows: Vec<RootRow> = sqlx::query_as(
            "SELECT c.id, c.version, c.anchor_json, sv.body_content \
             FROM prism_comments c \
             JOIN prism_versions sv \
               ON sv.tenant_id = c.tenant_id AND sv.prism_id = c.prism_id \
              AND sv.version = c.version \
             WHERE c.tenant_id = $1 AND c.prism_id = $2 AND c.parent_id IS NULL \
               AND c.anchor_kind = 'motion' AND c.status = 'open' \
               AND c.version < $3 \
             ORDER BY c.id ASC",
        )
        .bind(tenant)
        .bind(prism_id)
        .bind(version)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        (target_body, rows)
    };
    if root_rows.is_empty() {
        return Ok(());
    }
    let options = agents_prism::ValidateOptions { max_schema: 2 };
    let Ok(target_scene) = agents_prism::validate_scene(target_body.as_bytes(), options) else {
        return Ok(());
    };
    let mut source_scenes: BTreeMap<i32, Option<agents_prism::Scene>> = BTreeMap::new();
    let mut mapped = Vec::new();
    for (root_id, source_version, anchor, source_body) in root_rows {
        let source_scene = source_scenes
            .entry(source_version)
            .or_insert_with(|| agents_prism::validate_scene(source_body.as_bytes(), options).ok());
        let Some(source_scene) = source_scene.as_ref() else {
            mapped.push((
                root_id,
                source_version,
                agents_prism::MappingOutcome {
                    state: agents_prism::MappingState::NeedsReview,
                    anchor,
                    reason: Some("invalid_source_scene"),
                },
            ));
            continue;
        };
        let outcome = map_motion_anchor(
            source_version,
            version,
            source_scene,
            &target_scene,
            &anchor,
        );
        mapped.push((root_id, source_version, outcome));
    }
    let mut tx = pool
        .begin_tenant(tenant_id, None)
        .await
        .map_err(|_| internal())?;
    for (root_id, source_version, outcome) in mapped {
        let provenance = json!({
            "source": "mapped",
            "fromVersion": source_version,
            "reason": outcome.reason,
        });
        sqlx::query(
            "INSERT INTO prism_comment_placements \
               (tenant_id, prism_id, root_id, version, anchor_json, mapping_state, \
                placement_revision, provenance_json) \
             SELECT $1, $2, c.id, $4, $5, $6, 1, $7 \
             FROM prism_comments c \
             WHERE c.tenant_id = $1 AND c.prism_id = $2 AND c.id = $3 \
               AND c.parent_id IS NULL AND c.status = 'open' AND c.version < $4 \
             ON CONFLICT (tenant_id, prism_id, root_id, version) DO NOTHING",
        )
        .bind(tenant)
        .bind(prism_id)
        .bind(root_id)
        .bind(version)
        .bind(&outcome.anchor)
        .bind(outcome.state.as_str())
        .bind(&provenance)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
    }
    tx.commit().await.map_err(|_| internal())?;
    Ok(())
}
