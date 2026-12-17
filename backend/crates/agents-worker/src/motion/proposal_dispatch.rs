//! Pinned proposal context rebuild before every model dispatch (§6, addendum 13–14).
//!
//! Authorization, Prism liveness, base version, selected roots/replies/placements and the
//! projected design tokens are read in one `REPEATABLE READ` tenant snapshot. Any drift returns
//! stale so the caller sends nothing.

use agents_db::DbPool;
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_kernel::{TenantId, UserId};
use agents_motion::schema::Scene;
use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::files::{DispatchFileError, revalidate_dispatch_version_files};
use super::proposal_scope::{
    ScopePlan, StoredSelectedThread, build_context, build_scope_plan, load_selected_threads,
};
use super::proposal_validate::ProposalFlags;
use super::switches::MotionSwitches;

#[derive(Debug)]
pub(crate) enum RebuildError {
    Stale(&'static str),
    Failed(&'static str, &'static str),
    Paused,
    Internal,
}

pub(crate) struct DispatchContext {
    pub(crate) context_text: String,
    pub(crate) base_scene: Scene,
    pub(crate) selected: Vec<StoredSelectedThread>,
    pub(crate) plan: ScopePlan,
    pub(crate) source_sha256: String,
    pub(crate) model: String,
    pub(crate) flags: ProposalFlags,
}

fn request(
    user: UserId,
    action: &str,
    prism_id: Uuid,
    required_level: AccessLevel,
) -> AuthzRequest {
    AuthzRequest {
        user_id: user,
        feature_key: "prisms".to_owned(),
        permission: format!("prism.{action}"),
        resource_kind: "prism".to_owned(),
        resource_id: prism_id,
        required_level,
        target_org_unit_id: None,
    }
}

fn same_selected(left: &StoredSelectedThread, right: &StoredSelectedThread) -> bool {
    left.root_id == right.root_id
        && left.thread_revision == right.thread_revision
        && left.placement_revision == right.placement_revision
        && left.mapping_state == right.mapping_state
        && left.anchor == right.anchor
        && left.note == right.note
        && left.replies == right.replies
}

#[allow(
    clippy::too_many_arguments,
    reason = "dispatch rebuild needs the identity, claim fence and pinned proposal options"
)]
pub(crate) async fn rebuild_dispatch_context(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    prism_id: Uuid,
    proposal_id: Uuid,
    base_version: i32,
    scope: &str,
    flags: ProposalFlags,
    instruction: Option<&str>,
    attempts: i32,
    claimed_at: DateTime<Utc>,
) -> Result<DispatchContext, RebuildError> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool
        .begin_tenant_snapshot(tenant, Some(user))
        .await
        .map_err(|_| RebuildError::Internal)?;

    type LivePrism = (String, i32, Option<i32>, Option<String>);
    let live: Option<LivePrism> = sqlx::query_as(
        "SELECT p.kind, p.latest_version, prism_current_version(p.tenant_id, p.id), \
                v.validation_status \
         FROM prisms p \
         LEFT JOIN prism_versions v \
           ON v.tenant_id = p.tenant_id AND v.prism_id = p.id AND v.version = $3 \
         WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(base_version)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| RebuildError::Internal)?;
    let Some((kind, latest_version, current_version, validation_status)) = live else {
        return Err(RebuildError::Stale(
            "The film is no longer available. Request a new proposal.",
        ));
    };
    if kind != "motion" {
        return Err(RebuildError::Stale(
            "The film is no longer available. Request a new proposal.",
        ));
    }
    if latest_version != base_version
        || current_version != Some(base_version)
        || validation_status.as_deref() != Some("ok")
    {
        return Err(RebuildError::Stale(
            "The base version is no longer the validated head. Request a new proposal.",
        ));
    }
    for (action, level) in [("view", AccessLevel::View), ("edit", AccessLevel::Edit)] {
        if !RbacStore::allowed(&mut tx, &request(user, action, prism_id, level))
            .await
            .map_err(|_| RebuildError::Internal)?
        {
            return Err(RebuildError::Stale(
                "You can no longer edit this film. Request a new proposal.",
            ));
        }
    }

    type ProposalRow = (
        Uuid,
        String,
        i32,
        Option<DateTime<Utc>>,
        bool,
        Option<String>,
        Value,
        Option<String>,
    );
    let proposal: Option<ProposalRow> = sqlx::query_as(
        "SELECT owner_user_id, state, attempts, claimed_at, expires_at <= now(), instruction, \
                selected_threads_json, model \
         FROM prism_motion_proposals \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(proposal_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| RebuildError::Internal)?;
    let Some((
        owner,
        state,
        row_attempts,
        row_claimed,
        expired,
        row_instruction,
        selected_json,
        model,
    )) = proposal
    else {
        return Err(RebuildError::Stale(
            "The proposal is no longer available. Request a new proposal.",
        ));
    };
    if owner != user.as_uuid()
        || !matches!(state.as_str(), "generating" | "validating")
        || row_attempts != attempts
        || row_claimed != Some(claimed_at)
        || expired
    {
        return Err(RebuildError::Stale(
            "The proposal changed while it was running. Request a new proposal.",
        ));
    }
    let instruction = row_instruction.as_deref().or(instruction);
    let stored: Vec<StoredSelectedThread> =
        serde_json::from_value(selected_json).map_err(|_| RebuildError::Internal)?;
    let refs: Vec<(Uuid, i32, i32)> = stored
        .iter()
        .map(|thread| {
            (
                thread.root_id,
                thread.thread_revision,
                thread.placement_revision,
            )
        })
        .collect();

    let version: Option<(String, String, Option<Value>)> = sqlx::query_as(
        "SELECT body_content, content_sha256, design_snapshot_json FROM prism_versions \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(base_version)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| RebuildError::Internal)?;
    let Some((base_body, source_sha256, design_snapshot)) = version else {
        return Err(RebuildError::Stale(
            "The base version is no longer available. Request a new proposal.",
        ));
    };
    let base_scene = agents_prism::validate_scene(
        base_body.as_bytes(),
        agents_prism::ValidateOptions {
            max_schema: super::motion_max_schema(),
        },
    )
    .map_err(|_| RebuildError::Stale("The base version is no longer available."))?;
    match revalidate_dispatch_version_files(
        tx.conn(),
        tenant_uuid,
        prism_id,
        base_version,
        &base_scene,
    )
    .await
    {
        Ok(_) => {}
        Err(
            DispatchFileError::Expired | DispatchFileError::Denied | DispatchFileError::Mismatch,
        ) => {
            return Err(RebuildError::Stale(
                "An approved asset is no longer authorized. Request a new proposal.",
            ));
        }
        Err(DispatchFileError::NotFound) => {
            return Err(RebuildError::Failed(
                "asset_unavailable",
                "An approved asset is no longer available.",
            ));
        }
        Err(DispatchFileError::Internal) => return Err(RebuildError::Internal),
    }
    let selected = load_selected_threads(
        tx.conn(),
        tenant_uuid,
        prism_id,
        base_version,
        &base_scene,
        &refs,
    )
    .await
    .map_err(|_| {
        RebuildError::Stale("A selected note or placement changed. Request a new proposal.")
    })?;
    if selected.len() != stored.len()
        || selected
            .iter()
            .zip(stored.iter())
            .any(|(fresh, original)| !same_selected(fresh, original))
    {
        return Err(RebuildError::Stale(
            "A selected note, reply or placement changed. Request a new proposal.",
        ));
    }
    let plan = build_scope_plan(&base_scene, &selected, scope).map_err(|_| {
        RebuildError::Stale("A selected note is not placeable. Request a new proposal.")
    })?;
    let context = build_context(
        &base_scene,
        base_version,
        &selected,
        &plan,
        design_snapshot.as_ref(),
        instruction,
        scope,
        flags.allow_duration_change,
        flags.allow_asset_replacement,
        flags.allow_reparenting,
    )
    .map_err(|_| {
        RebuildError::Stale("The proposal context could not be rebuilt. Request a new proposal.")
    })?;
    let context_text = serde_json::to_string(&context).map_err(|_| RebuildError::Internal)?;
    if !MotionSwitches::from_env(tenant_uuid).proposals {
        tx.rollback().await.map_err(|_| RebuildError::Internal)?;
        return Err(RebuildError::Paused);
    }
    tx.commit().await.map_err(|_| RebuildError::Internal)?;
    Ok(DispatchContext {
        context_text,
        base_scene,
        selected,
        plan,
        source_sha256,
        model: model.unwrap_or_default(),
        flags,
    })
}
