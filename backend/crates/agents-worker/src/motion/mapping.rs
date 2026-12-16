//! Post-commit version mapping of open Motion comment threads (§5): one placement per root and
//! destination version, inserted idempotently without ever replacing an existing revision.

use std::collections::BTreeMap;

use agents_db::DbPool;
use agents_kernel::TenantId;
use agents_prism::motion_mapping::map_motion_anchor;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::WorkerError;

/// Creates missing placements on `version` for every open motion root of an earlier version.
/// Existing placements (including a newer manual re-pin) are left untouched. Returns how many
/// placements were inserted.
///
/// # Errors
/// Returns a database error on failure.
pub async fn map_motion_placements(
    pool: &DbPool,
    tenant: TenantId,
    prism_id: Uuid,
    version: i32,
) -> Result<u64, WorkerError> {
    let tenant_uuid = tenant.as_uuid();
    type RootRow = (Uuid, i32, Value, String);
    let (target_body, root_rows): (String, Vec<RootRow>) = {
        let mut tx = pool.begin_tenant(tenant, None).await?;
        let target: Option<(String, String)> = sqlx::query_as(
            "SELECT p.kind, v.body_content \
             FROM prisms p \
             JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
               AND v.version = $3 \
             WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await?;
        let Some((kind, target_body)) = target else {
            tx.commit().await?;
            return Ok(0);
        };
        if kind != "motion" {
            tx.commit().await?;
            return Ok(0);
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
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(version)
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        (target_body, rows)
    };
    if root_rows.is_empty() {
        return Ok(0);
    }
    let options = agents_prism::ValidateOptions { max_schema: 2 };
    let Ok(target_scene) = agents_prism::validate_scene(target_body.as_bytes(), options) else {
        return Ok(0);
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
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let mut inserted = 0_u64;
    for (root_id, source_version, outcome) in mapped {
        let provenance = json!({
            "source": "mapped",
            "fromVersion": source_version,
            "reason": outcome.reason,
        });
        inserted += sqlx::query(
            "INSERT INTO prism_comment_placements \
               (tenant_id, prism_id, root_id, version, anchor_json, mapping_state, \
                placement_revision, provenance_json) \
             SELECT $1, $2, c.id, $4, $5, $6, 1, $7 \
             FROM prism_comments c \
             WHERE c.tenant_id = $1 AND c.prism_id = $2 AND c.id = $3 \
               AND c.parent_id IS NULL AND c.status = 'open' AND c.version < $4 \
             ON CONFLICT (tenant_id, prism_id, root_id, version) DO NOTHING",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(root_id)
        .bind(version)
        .bind(&outcome.anchor)
        .bind(outcome.state.as_str())
        .bind(&provenance)
        .execute(tx.conn())
        .await?
        .rows_affected();
    }
    tx.commit().await?;
    Ok(inserted)
}
