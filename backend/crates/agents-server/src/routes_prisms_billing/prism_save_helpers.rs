//! Design/language helpers shared by Prism creation, versioning and answer saves.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_kernel::{ApiError, ErrorCode, FieldError, UserId};
use agents_mcp::jcs::sha256_hex;
use agents_prism::patching::apply_data_rid_patches;
use agents_prism::{ManifestFileEntry, PrismKind};
use agents_sandbox::CodeLanguage;
use agents_sandbox::artifact_tags::slugify;
use serde_json::Value;
use uuid::Uuid;

use super::prism_save::{ArtifactSaveBase, SavedArtifact};
use super::prism_sync::resolve_design_snapshot;
use super::shared::authorize;

pub(super) fn prism_kind_str(kind: PrismKind) -> &'static str {
    match kind {
        PrismKind::Html => "html",
        PrismKind::React => "react",
        PrismKind::Markdown => "markdown",
        PrismKind::Mermaid => "mermaid",
        PrismKind::Svg => "svg",
        PrismKind::Deck => "deck",
        PrismKind::Code => "code",
        PrismKind::Motion => "motion",
    }
}

pub(super) fn parse_prism_kind(value: &str) -> Option<PrismKind> {
    match value {
        "html" => Some(PrismKind::Html),
        "react" => Some(PrismKind::React),
        "markdown" => Some(PrismKind::Markdown),
        "mermaid" => Some(PrismKind::Mermaid),
        "svg" => Some(PrismKind::Svg),
        "deck" => Some(PrismKind::Deck),
        "code" => Some(PrismKind::Code),
        "motion" => Some(PrismKind::Motion),
        _ => None,
    }
}

/// Reauthorizes the live Prism named by a committed creation replay before returning it.
pub(super) async fn reauthorize_creation_replay(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    kind: PrismKind,
    replay_body: &Value,
) -> Result<(), ApiError> {
    let created_id = replay_body
        .get("id")
        .and_then(Value::as_str)
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
    let live: Option<String> = sqlx::query_scalar(
        "SELECT kind FROM prisms \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR SHARE",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(created_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    if live.as_deref() != Some(prism_kind_str(kind)) {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    let allowed = RbacStore::allowed(
        tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: "prisms".to_owned(),
            permission: "prism.view".to_owned(),
            resource_kind: "prism".to_owned(),
            resource_id: created_id,
            required_level: AccessLevel::View,
            target_org_unit_id: None,
        },
    )
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    if !allowed {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    Ok(())
}

/// `MOTION_MAX_SCHEMA`: 1 (default) or 2; schema-2 writes stay off until every reader ships.
pub(super) fn motion_max_schema() -> u8 {
    agents_worker::motion::motion_max_schema()
}

/// A Motion version body must pass the typed scene validator before it is stored.
pub(super) fn validate_motion_body(kind: PrismKind, body: &str) -> Result<(), ApiError> {
    if kind != PrismKind::Motion {
        return Ok(());
    }
    agents_prism::validate_scene(
        body.as_bytes(),
        agents_prism::ValidateOptions {
            max_schema: motion_max_schema(),
        },
    )
    .map(|_| ())
    .map_err(|err| {
        ApiError::new(ErrorCode::MotionInvalid)
            .details(serde_json::json!({ "code": err.code(), "path": err.path() }))
    })
}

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

pub(super) fn known_shown_for(base: &ArtifactSaveBase, prism_id: Uuid) -> Option<i32> {
    base.known_prisms
        .as_ref()
        .and_then(|known| known.iter().find(|entry| entry.prism_id == prism_id))
        .and_then(|entry| entry.shown_version)
}

/// Builds a message-scoped binding key that is parser-compatible (`^[a-z0-9-]+$`, <= 64 chars)
/// and invariant under `slugify`, so follow-up turns can round-trip it as a tag `id`.
pub(crate) fn scoped_binding_key(raw_slug: &str, message_id: Uuid, ordinal: i32) -> String {
    let digest = sha256_hex(&format!("{message_id}:{ordinal}:{raw_slug}"));
    let suffix = digest.get(..8).unwrap_or("00000000");
    let clean: String = slugify(raw_slug)
        .chars()
        .map(|ch| if ch == '_' { '-' } else { ch })
        .collect();
    let mut normalized = String::with_capacity(clean.len());
    let mut last_dash = true;
    for ch in clean.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            normalized.push(ch);
            last_dash = false;
        } else if ch == '-' && !last_dash {
            normalized.push('-');
            last_dash = true;
        }
    }
    let trimmed = normalized.trim_matches('-');
    let base = if trimmed.is_empty() {
        "artifact"
    } else {
        trimmed
    };
    let max_prefix = 64 - 1 - suffix.len();
    let prefix: String = base
        .chars()
        .take(max_prefix)
        .collect::<String>()
        .trim_end_matches('-')
        .to_owned();
    let prefix = if prefix.is_empty() {
        "artifact".to_owned()
    } else {
        prefix
    };
    format!("{prefix}-{suffix}")
}

/// The version a browser saved for this answer before the server did. Those occurrences carry the
/// browser's own message id, so only the text, kind, ordinal and time tie them to the stored
/// message; without a unique match, opening an old card must not guess.
pub(super) async fn saved_by_old_client(
    tx: &mut TenantTx<'_>,
    tenant: Uuid,
    chat: Uuid,
    message_id: Uuid,
    ordinal: i32,
    sha: &str,
    kind: &str,
) -> Result<Option<SavedArtifact>, ApiError> {
    let mut rows: Vec<(String, Uuid, i32, i32, String)> = sqlx::query_as(
        "SELECT o.slug, o.prism_id, o.version, p.latest_version, p.kind \
         FROM chat_prism_occurrences o \
         JOIN prisms p ON p.tenant_id = o.tenant_id AND p.id = o.prism_id AND p.deleted_at IS NULL \
         JOIN chat_messages m ON m.tenant_id = o.tenant_id AND m.session_id = o.chat_id AND m.id = $3 \
         WHERE o.tenant_id = $1 AND o.chat_id = $2 AND o.content_sha256 = $4 \
           AND o.ordinal = $5 AND p.kind = $6 AND o.outcome = 'saved' \
           AND o.message_id LIKE 'a-%' AND o.created_at >= m.created_at \
         ORDER BY o.created_at LIMIT 2",
    )
    .bind(tenant)
    .bind(chat)
    .bind(message_id)
    .bind(sha)
    .bind(ordinal)
    .bind(kind)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    if rows.len() != 1 {
        return Ok(None);
    }
    let Some((binding_key, prism_id, version, latest_version, kind)) = rows.pop() else {
        return Ok(None);
    };
    Ok(Some(SavedArtifact {
        binding_key,
        prism_id,
        version,
        latest_version,
        kind,
        sha256: sha.to_owned(),
        ordinal,
        base_version: None,
        created_new: false,
    }))
}

/// Binds the old card's slug to the legacy saved Prism when this chat has none yet, without
/// lowering a newer binding of the same Prism.
pub(super) async fn reconcile_legacy_binding(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    chat: Uuid,
    saved: &SavedArtifact,
    kind: &str,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO chat_prism_bindings \
           (tenant_id, chat_id, slug, prism_id, kind, latest_version, latest_sha256, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, now()) \
         ON CONFLICT (tenant_id, chat_id, slug) DO UPDATE SET \
           prism_id = EXCLUDED.prism_id, kind = EXCLUDED.kind, \
           latest_version = CASE WHEN chat_prism_bindings.prism_id = EXCLUDED.prism_id \
             THEN GREATEST(chat_prism_bindings.latest_version, EXCLUDED.latest_version) \
             ELSE EXCLUDED.latest_version END, \
           latest_sha256 = CASE WHEN chat_prism_bindings.prism_id = EXCLUDED.prism_id \
               AND chat_prism_bindings.latest_version > EXCLUDED.latest_version \
             THEN chat_prism_bindings.latest_sha256 ELSE EXCLUDED.latest_sha256 END, \
           updated_at = now()",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(chat)
    .bind(&saved.binding_key)
    .bind(saved.prism_id)
    .bind(kind)
    .bind(saved.version)
    .bind(&saved.sha256)
    .execute(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(())
}

/// Returns whether `user_id` currently holds an `'active'` membership in the transaction's tenant.
/// Takes `FOR SHARE` on the membership row so a concurrent suspension serializes with the caller.
pub(super) async fn is_active_tenant_member(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
) -> Result<bool, ApiError> {
    let active: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM tenant_memberships \
         WHERE tenant_id = $1 AND user_id = $2 AND status = 'active' \
         FOR SHARE",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(active.is_some())
}

/// Normalizes CRLF and lone CR line endings to LF so fence containment matches web normalization.
pub(super) fn normalize_line_endings(input: &str) -> String {
    input.replace("\r\n", "\n").replace('\r', "\n")
}

/// Returns whether `principal` currently holds `prism.view` on `prism_id`.
pub(super) async fn can_view_prism(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    prism_id: Uuid,
) -> bool {
    authorize(
        tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: "prisms".to_owned(),
            permission: "prism.view".to_owned(),
            resource_kind: "prism".to_owned(),
            resource_id: prism_id,
            required_level: AccessLevel::View,
            target_org_unit_id: None,
        },
        ErrorCode::NotFound,
    )
    .await
    .is_ok()
}

/// Returns true when the stored `body_content` of `(prism_id, version)` matches `body` after
/// line-ending normalization (`\r\n` / `\r` -> `\n`), allowing legacy CRLF occurrences saved before
/// LF normalization to replay while keeping canonical LF for all new saves.
pub(super) async fn matches_version_normalized_body(
    tx: &mut TenantTx<'_>,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
    body: &str,
) -> Result<bool, ApiError> {
    let stored_body: Option<String> = sqlx::query_scalar(
        "SELECT body_content FROM prism_versions \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(stored_body
        .is_some_and(|stored| normalize_line_endings(&stored) == normalize_line_endings(body)))
}

/// Returns true only when `body` matches the exact invalid predecessor version that automatic
/// repair replaced (`repaired_from_version`), never an unrelated earlier version.
pub(super) async fn matches_repaired_predecessor(
    tx: &mut TenantTx<'_>,
    tenant: Uuid,
    prism_id: Uuid,
    repaired_from_version: Option<i32>,
    body: &str,
) -> Result<bool, ApiError> {
    let Some(pre_version) = repaired_from_version else {
        return Ok(false);
    };
    matches_version_normalized_body(tx, tenant, prism_id, pre_version, body).await
}

pub fn entry_file_for(kind: PrismKind, language: Option<CodeLanguage>) -> String {
    match kind {
        PrismKind::Html => "index.html",
        PrismKind::React => "App.tsx",
        PrismKind::Svg => "image.svg",
        PrismKind::Mermaid => "diagram.mmd",
        PrismKind::Deck => "deck.json",
        PrismKind::Motion => "motion.json",
        PrismKind::Markdown => "README.md",
        PrismKind::Code => match language {
            Some(CodeLanguage::Javascript) => "main.js",
            Some(CodeLanguage::Typescript) => "main.ts",
            _ => "main.py",
        },
    }
    .to_owned()
}

pub fn content_type_for(kind: PrismKind) -> &'static str {
    match kind {
        PrismKind::Html => "text/html",
        PrismKind::React => "text/tsx",
        PrismKind::Svg => "image/svg+xml",
        PrismKind::Mermaid => "text/vnd.mermaid",
        PrismKind::Deck => "application/json",
        PrismKind::Motion => "application/json",
        PrismKind::Markdown => "text/markdown",
        PrismKind::Code => "text/plain",
    }
}

pub fn language_from_entry(entry_file: &str) -> Option<CodeLanguage> {
    let lower = entry_file.to_ascii_lowercase();
    if lower.ends_with(".ts") || lower.ends_with(".tsx") {
        Some(CodeLanguage::Typescript)
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") {
        Some(CodeLanguage::Javascript)
    } else if lower.ends_with(".py") {
        Some(CodeLanguage::Python)
    } else {
        None
    }
}

pub fn parse_stored_language(value: Option<&str>) -> Option<CodeLanguage> {
    match value {
        Some("python") => Some(CodeLanguage::Python),
        Some("javascript") => Some(CodeLanguage::Javascript),
        Some("typescript") => Some(CodeLanguage::Typescript),
        _ => None,
    }
}

/// Moves one chat binding (by tag slug) onto a Prism version, creating the binding
/// when the answer's tag is new to this chat.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per stored binding column"
)]
pub(super) async fn upsert_binding(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    chat: Uuid,
    binding_key: &str,
    prism_id: Uuid,
    kind: &str,
    version: i32,
    sha: &str,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO chat_prism_bindings \
           (tenant_id, chat_id, slug, prism_id, kind, latest_version, latest_sha256, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, now()) \
         ON CONFLICT (tenant_id, chat_id, slug) DO UPDATE SET \
           prism_id = EXCLUDED.prism_id, kind = EXCLUDED.kind, \
           latest_version = EXCLUDED.latest_version, \
           latest_sha256 = EXCLUDED.latest_sha256, updated_at = now()",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(chat)
    .bind(binding_key)
    .bind(prism_id)
    .bind(kind)
    .bind(version)
    .bind(sha)
    .execute(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(())
}

/// The version the prompt showed for the Prism this save is versioning, when the turn knew it.
pub(super) fn shown_base_version(base: &ArtifactSaveBase, prism_id: Uuid) -> Option<i32> {
    known_shown_for(base, prism_id)
        .or_else(|| known_head_for(base, prism_id))
        .or_else(|| {
            (base.explicit_prism_id == Some(prism_id))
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

/// The body a new version stores, decided without trusting the caller: `patch` and
/// `bodyContent` are alternatives, never both, and a patch always applies to the stored base.
/// `stored` is the latest version's body read under the prism row lock (empty when no patch).
pub(crate) fn version_content(
    patch: Option<&[agents_prism::patching::RidPatchOp]>,
    body_content: Option<&str>,
    caller_base: Option<&str>,
    stored: &str,
) -> Result<String, ErrorCode> {
    if patch.is_some() && body_content.is_some() {
        return Err(ErrorCode::InvalidRequest);
    }
    let Some(patch) = patch else {
        return Ok(body_content.unwrap_or_default().to_owned());
    };
    if caller_base.is_some_and(|base| base != stored) {
        return Err(ErrorCode::Conflict);
    }
    apply_data_rid_patches(stored, patch).map_err(|err| ApiError::from(err).code)
}

pub(super) fn internal() -> ApiError {
    ApiError::new(ErrorCode::Internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_binding_key_is_slugify_invariant_and_bounded() {
        let msg = Uuid::now_v7();
        for (raw, ordinal) in [
            ("chart", 0),
            ("my_chart_2", 1),
            ("", 2),
            ("Chart: With Spaces!", 0),
            (&"a".repeat(100), 3),
        ] {
            let scoped = scoped_binding_key(raw, msg, ordinal);
            assert!(scoped.len() <= 64, "too long: {scoped}");
            assert!(
                scoped
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-'),
                "invalid chars: {scoped}"
            );
            assert_eq!(slugify(&scoped), scoped, "not slugify-invariant: {scoped}");
        }
        let k0 = scoped_binding_key("chart", msg, 0);
        let k1 = scoped_binding_key("chart", msg, 1);
        assert_ne!(k0, k1);
    }
}
