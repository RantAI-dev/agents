//! Post-commit version mapping of open Motion comment threads (§5): one placement per root and
//! destination version, inserted idempotently. A projection uses only the durable per-version
//! lineage record and the latest prior placement (manual placements take precedence).

use std::collections::{BTreeMap, HashMap};

use agents_db::DbPool;
use agents_kernel::TenantId;
use agents_prism::{MappingOutcome, Scene, VersionLineage, map_motion_anchor};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::WorkerError;

fn chain_for(
    records: &BTreeMap<i32, VersionLineage>,
    source_version: i32,
    target_version: i32,
) -> Vec<VersionLineage> {
    let mut chain = Vec::new();
    let Some(mut version) = source_version.checked_add(1) else {
        return chain;
    };
    while version <= target_version {
        if let Some(record) = records.get(&version) {
            chain.push(record.clone());
        }
        let Some(next) = version.checked_add(1) else {
            break;
        };
        version = next;
    }
    chain
}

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
    type RootRow = (Uuid, i32, Value);
    type PlacementRow = (Uuid, i32, Value, String, Value);
    type LoadedRows = (
        Vec<(i32, String)>,
        Vec<(i32, Option<Value>)>,
        Vec<PlacementRow>,
    );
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
            "SELECT c.id, c.version, c.anchor_json \
             FROM prism_comments c \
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
    let root_ids: Vec<Uuid> = root_rows.iter().map(|(root_id, _, _)| *root_id).collect();
    let (version_bodies, lineage_records, placements): LoadedRows = {
        let mut tx = pool.begin_tenant(tenant, None).await?;
        let bodies: Vec<(i32, String)> = sqlx::query_as(
            "SELECT version, body_content FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version <= $3",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(version)
        .fetch_all(tx.conn())
        .await?;
        let lineages: Vec<(i32, Option<Value>)> = sqlx::query_as(
            "SELECT version, lineage_json FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version <= $3 AND version > 1 \
             ORDER BY version ASC",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(version)
        .fetch_all(tx.conn())
        .await?;
        let placement_rows: Vec<PlacementRow> = sqlx::query_as(
            "SELECT root_id, version, anchor_json, mapping_state, provenance_json \
             FROM prism_comment_placements \
             WHERE tenant_id = $1 AND prism_id = $2 AND version < $3 \
               AND root_id = ANY($4) \
             ORDER BY root_id ASC, version DESC",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(version)
        .bind(root_ids)
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        (bodies, lineages, placement_rows)
    };
    let mut bodies_by_version: BTreeMap<i32, String> = BTreeMap::new();
    for (row_version, body) in version_bodies {
        bodies_by_version.insert(row_version, body);
    }
    let mut latest_placement: HashMap<Uuid, (i32, Value, String, Value)> = HashMap::new();
    for (root_id, placement_version, anchor, mapping_state, provenance) in placements {
        latest_placement.entry(root_id).or_insert((
            placement_version,
            anchor,
            mapping_state,
            provenance,
        ));
    }
    let mut lineages: BTreeMap<i32, VersionLineage> = BTreeMap::new();
    for (record_version, raw) in lineage_records {
        if let Some(value) = raw
            && let Some(record) = VersionLineage::from_json(&value)
            && record.to_version == record_version
        {
            lineages.insert(record_version, record);
        }
    }
    let mut source_scenes: BTreeMap<i32, Option<Scene>> = BTreeMap::new();
    let mut mapped = Vec::new();
    for (root_id, root_version, root_anchor) in root_rows {
        let (source_version, source_anchor, source_state, source_provenance) =
            if let Some((placement_version, anchor, mapping_state, provenance)) =
                latest_placement.get(&root_id)
            {
                (
                    *placement_version,
                    anchor.clone(),
                    mapping_state.clone(),
                    provenance.clone(),
                )
            } else {
                (
                    root_version,
                    root_anchor.clone(),
                    "original".to_owned(),
                    Value::Null,
                )
            };
        let source_scene = source_scenes.entry(source_version).or_insert_with(|| {
            bodies_by_version
                .get(&source_version)
                .and_then(|body| agents_prism::validate_scene(body.as_bytes(), options).ok())
        });
        let outcome = if let Some(scene) = source_scene {
            let chain = chain_for(&lineages, source_version, version);
            map_motion_anchor(
                source_version,
                version,
                scene,
                &target_scene,
                &chain,
                &source_anchor,
            )
        } else {
            MappingOutcome::needs_review(&source_anchor, "invalid_source_scene")
        };
        mapped.push((
            root_id,
            source_version,
            source_state,
            source_provenance,
            outcome,
        ));
    }
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let mut inserted = 0_u64;
    for (root_id, source_version, source_state, source_provenance, outcome) in mapped {
        let mut provenance = json!({
            "source": "mapped",
            "fromVersion": source_version,
            "fromMappingState": source_state,
            "reason": outcome.reason,
        });
        if source_state == "manually_pinned"
            && let Some(map) = provenance.as_object_mut()
        {
            map.insert("fromManualProvenance".to_owned(), source_provenance.clone());
        }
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
