//! Creation of a brand-new Prism for a chat artifact, with its first immutable version.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, PrismId};
use agents_mcp::jcs::sha256_hex;
use agents_prism::{ManifestFileEntry, PrismKind, build_manifest};
use agents_sandbox::artifact_tags::{ParsedArtifact, kind_slug};
use chrono::Utc;
use uuid::Uuid;

use super::prism_save::ArtifactSaveBase;
use super::prism_save_helpers::{
    content_type_for, design_for_base, entry_file_for, internal, upsert_binding,
};

pub(super) struct CreatedPrism {
    pub(super) prism_id: Uuid,
    pub(super) version: i32,
}

/// Creates a brand-new Prism for an artifact and moves this chat's binding onto it. Used for a
/// first binding, a kind switch, and a binding whose Prism was deleted.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per stored row this creates"
)]
pub(super) async fn create_prism_for_artifact(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    chat: Uuid,
    binding_key: &str,
    artifact: &ParsedArtifact,
    base: &ArtifactSaveBase,
    sha: &str,
) -> Result<CreatedPrism, ApiError> {
    let (design_system_id, design_snapshot) = design_for_base(tx, base).await?;
    let admitted_grants = if artifact.kind == PrismKind::Motion {
        super::motion_admission::admit_new_motion_prism(
            tx.conn(),
            principal.tenant_id.as_uuid(),
            principal.user_id.as_uuid(),
            &artifact.body,
            None,
        )
        .await?
        .file_grants
    } else {
        Vec::new()
    };
    let prism_id = Uuid::now_v7();
    let language = if artifact.kind == PrismKind::Code {
        artifact.language
    } else {
        None
    };
    let entry_file = entry_file_for(artifact.kind, language);
    let manifest = build_manifest(
        PrismId::from_uuid(prism_id),
        principal.tenant_id,
        1,
        artifact.kind,
        entry_file.clone(),
        vec![ManifestFileEntry {
            path: entry_file.clone(),
            content_type: content_type_for(artifact.kind).to_owned(),
            size_bytes: u64::try_from(artifact.body.len()).unwrap_or_default(),
            sha256_hex: sha256_hex(&artifact.body),
        }],
    )
    .map_err(ApiError::from)?;
    let title: String = artifact
        .title
        .trim()
        .chars()
        .take(200)
        .collect::<String>()
        .trim()
        .to_owned();
    let title = if title.is_empty() {
        agents_sandbox::artifact_tags::default_title(artifact.kind).to_owned()
    } else {
        title
    };
    let created = Utc::now();
    sqlx::query(
        "INSERT INTO prisms \
           (id, tenant_id, owner_user_id, kind, title, design_system_id, latest_version, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, 1, $7, $7)",
    )
    .bind(prism_id)
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .bind(kind_slug(artifact.kind))
    .bind(&title)
    .bind(design_system_id)
    .bind(created)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    sqlx::query(
        "INSERT INTO prism_versions \
           (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, \
            design_snapshot_json, entry_file, language, created_at, model, validation_status, origin) \
         VALUES ($1, $2, $3, 1, $4, $5, $6, $7, $8, $9, $10, $11, 'pending', 'ai')",
    )
    .bind(Uuid::now_v7())
    .bind(principal.tenant_id.as_uuid())
    .bind(prism_id)
    .bind(manifest.s3_object_key())
    .bind(&manifest.content_sha256)
    .bind(&artifact.body)
    .bind(design_snapshot.as_ref())
    .bind(&entry_file)
    .bind(language.map(|l| l.as_str()))
    .bind(created)
    .bind(base.model.as_deref())
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    super::motion_version_identity::persist_version_identity(
        tx.conn(),
        artifact.kind == PrismKind::Motion,
        principal.tenant_id.as_uuid(),
        prism_id,
        1,
        &manifest.content_sha256,
        design_snapshot.as_ref(),
    )
    .await?;
    if artifact.kind == PrismKind::Motion {
        agents_worker::motion::store_version_file_grants(
            tx.conn(),
            principal.tenant_id.as_uuid(),
            prism_id,
            1,
            &admitted_grants,
        )
        .await
        .map_err(|_| internal())?;
    }
    crate::routes_assets::pins::resolve_and_pin_saved_artifact(
        tx,
        principal,
        &crate::routes_assets::pins::VersionPinRequest {
            prism_id,
            version: 1,
            chat_id: Some(chat),
            run_id: base.turn_run_id,
            message_id: base.turn_message_id,
            base_prism_id: None,
            base_version: None,
            selected_handles: base.selected_handles.clone(),
            require_source_access_for_base: false,
        },
        kind_slug(artifact.kind),
        &artifact.body,
    )
    .await?;
    RbacStore::upsert_resource_grant(
        tx,
        "prism",
        prism_id,
        PrincipalKind::User,
        principal.user_id.as_uuid(),
        AccessLevel::Admin,
    )
    .await
    .map_err(|_| internal())?;
    // The binding names this Prism wholesale: a kind switch must not inherit the old Prism's
    // version or digest (the `GREATEST(...)` mix the old upsert produced).
    upsert_binding(
        tx,
        principal,
        chat,
        binding_key,
        prism_id,
        kind_slug(artifact.kind),
        1,
        sha,
    )
    .await?;
    Ok(CreatedPrism {
        prism_id,
        version: 1,
    })
}
