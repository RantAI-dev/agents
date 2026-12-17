//! The one server-side save of an answer's artifact as a Prism version.
//!
//! The browser used to create or version the Prism and then record the occurrence in separate
//! calls, so two tabs or a lost request duplicated work and an unwatched answer was never saved.
//! Here the occurrence key `(tenant, chat, message, ordinal)` is locked first, the message is
//! re-checked against the stored row, and the Prism version and the occurrence land together.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::rbac::{AccessLevel, AuthzRequest, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, PrismId};
use agents_mcp::jcs::sha256_hex;
use agents_prism::{ManifestFileEntry, PrismKind, build_manifest};
use chrono::Utc;
use serde_json::Value;
use uuid::Uuid;

use super::prism_occurrence::write_occurrence;
use super::prism_save_helpers::{
    advisory_lock, can_view_prism, design_for_base, effective_design_for_version, internal,
    is_known_prism, known_head_for, known_shown_for, matches_repaired_predecessor,
    matches_version_normalized_body, reconcile_legacy_binding, saved_by_old_client,
    scoped_binding_key, shown_base_version, upsert_binding,
};
pub(crate) use super::prism_save_helpers::{check_language_conflict, set_entry_file_metadata};
pub use super::prism_save_helpers::{
    content_type_for, entry_file_for, language_from_entry, parse_stored_language,
};
use super::shared::authorize;
use agents_sandbox::artifact_tags::{ParsedArtifact, kind_slug};

/// One Prism this turn's prompt showed: the version whose source was shown (when any)
/// and the physical head observed when the prompt was built (when known).
#[derive(Debug, Clone)]
pub struct KnownPrism {
    pub prism_id: Uuid,
    pub shown_version: Option<i32>,
    pub head_version: Option<i32>,
}

/// What the run already knows when it asks for a save: the design system its prompt was built
/// with, and whether the person chose this answer over versions saved elsewhere since.
#[derive(Debug, Clone, Default)]
pub struct ArtifactSaveBase {
    pub design_system_id: Option<Uuid>,
    pub design_snapshot: Option<Value>,
    /// Resolve the design system again even when the request repeats the Prism's design system.
    pub refresh_design: bool,
    pub replace_newer: bool,
    /// The exact Prism head a deliberate overwrite chose when replacing a recorded conflict.
    pub expected_version: Option<i32>,
    /// Internal: the exact physical head already confirmed for a recorded-conflict overwrite, so
    /// `stale_published` does not loop on 409 while a concurrent move past this head still conflicts.
    pub confirmed_replace_version: Option<i32>,
    /// The model this turn runs, recorded on every version the save writes.
    pub model: Option<String>,
    /// The Prism whose head the prompt carried, and that head's version: a save
    /// conflicts only when the head has moved past it since the prompt was built.
    pub known_prism_id: Option<Uuid>,
    pub expected_head: Option<i32>,
    /// The Prisms this turn's prompt showed (`None` on a manual save without stored turn
    /// context; `Some(vec![])` means the turn showed none).
    pub known_prisms: Option<Vec<KnownPrism>>,
    /// An explicit edit intent the caller resolved for this answer: the Prism it
    /// named, with the head it had when the prompt was built. Applies only when
    /// the caller asserts it (a single same-kind artifact in the answer).
    pub explicit_prism_id: Option<Uuid>,
    pub explicit_kind: Option<String>,
    /// True when an explicit edit intent deliberately chose to restore an older version of
    /// `explicit_prism_id`.
    pub explicit_restore: bool,
    /// Specific Prism ID whose restore intent is permitted (used when `explicit_prism_id` is not
    /// set, e.g. manual save of a truncated turn).
    pub explicit_restore_prism_id: Option<Uuid>,
    /// True when creating a new Prism or version is blocked because the answer was truncated and
    /// `keepIncomplete` was not set. Enforced under the occurrence lock so concurrent deletion of
    /// a previously saved Prism cannot bypass truncation gating.
    pub truncated_blocked: bool,
    /// True when creating a new Prism or version is blocked because the answer still contains an
    /// unrestored guard placeholder. Enforced under the occurrence lock.
    pub placeholder_blocked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedArtifact {
    pub binding_key: String,
    pub prism_id: Uuid,
    pub version: i32,
    pub latest_version: i32,
    pub kind: String,
    pub sha256: String,
    pub ordinal: i32,
    /// The head the answer was built on, when the server knew it.
    pub base_version: Option<i32>,
    /// True only when this save wrote a new Immutable version (not a replay or equal-body save).
    pub created_new: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotSavedReason {
    Incomplete,
    EmptyBody,
    Incognito,
    IneligibleMessage,
    Forbidden,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved(SavedArtifact),
    Conflict {
        binding_key: String,
        prism_id: Uuid,
        latest_version: i32,
        kind: String,
        base_version: Option<i32>,
    },
    NotSaved {
        reason: NotSavedReason,
        binding_key: String,
        kind: String,
    },
}

type EligibilityRow = (
    bool,
    Option<String>,
    Option<String>,
    Option<bool>,
    Option<String>,
    Vec<i32>,
);
type HeadVersionRow = (String, Option<String>, Option<String>, Option<Value>);

struct CreatedPrism {
    prism_id: Uuid,
    version: i32,
}

/// Creates a brand-new Prism for an artifact and moves this chat's binding onto it. Used for a
/// first binding, a kind switch, and a binding whose Prism was deleted.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per stored row this creates"
)]
async fn create_prism_for_artifact(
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
    .bind(design_snapshot)
    .bind(&entry_file)
    .bind(language.map(|l| l.as_str()))
    .bind(created)
    .bind(base.model.as_deref())
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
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

/// Saves one artifact of a stored assistant message, exactly once per
/// `(tenant, chat, message, ordinal)`. A replay returns the stored occurrence and writes
/// nothing; a conflict or a refusal writes nothing either, so the caller decides how to report it.
///
/// # Errors
/// `InvalidRequest` for a negative ordinal, `Internal` when the database refuses.
pub async fn save_answer_artifact(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    chat: Uuid,
    message_id: Uuid,
    ordinal: i32,
    artifact: &ParsedArtifact,
    base: &ArtifactSaveBase,
) -> Result<SaveOutcome, ApiError> {
    if ordinal < 0 {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    let kind = kind_slug(artifact.kind).to_owned();
    let raw_slug = artifact
        .named_slug
        .clone()
        .unwrap_or_else(|| artifact.slug.clone());
    let scoped_key = scoped_binding_key(&raw_slug, message_id, ordinal);
    let early_key = if artifact.unnamed || artifact.from_fence {
        scoped_key.clone()
    } else {
        raw_slug.clone()
    };
    if artifact.incomplete {
        return Ok(SaveOutcome::NotSaved {
            reason: NotSavedReason::Incomplete,
            binding_key: early_key,
            kind,
        });
    }
    if artifact.body.trim().is_empty() {
        return Ok(SaveOutcome::NotSaved {
            reason: NotSavedReason::EmptyBody,
            binding_key: early_key,
            kind,
        });
    }

    let tenant = principal.tenant_id.as_uuid();
    let occ_key = format!("{tenant}:{chat}:{message_id}:{ordinal}");
    advisory_lock(tx, &occ_key).await?;

    let mut forced_target: Option<(Uuid, i32)> = None;
    let mut conflict_slug: Option<String> = None;
    let mut conflict_base_version: Option<Option<i32>> = None;

    // Replay first: whoever saved this occurrence already decided its Prism and version. A
    // recorded conflict stays one until the caller deliberately names the current head to replace.
    type StoredOccurrenceRow = (
        Uuid,
        i32,
        String,
        String,
        String,
        Option<i32>,
        Option<String>,
        Option<i32>,
    );
    let stored: Option<StoredOccurrenceRow> = sqlx::query_as(
        "SELECT prism_id, version, slug, content_sha256, outcome, base_version, repair_status, \
                repaired_from_version \
         FROM chat_prism_occurrences \
         WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = $4",
    )
    .bind(tenant)
    .bind(chat)
    .bind(message_id.to_string())
    .bind(ordinal)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    if let Some((
        prism_id,
        version,
        slug,
        sha,
        outcome,
        base_version,
        repair_status,
        repaired_from_version,
    )) = stored
    {
        let prism_now: Option<(i32, String)> = sqlx::query_as(
            "SELECT latest_version, kind FROM prisms WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
        )
        .bind(tenant)
        .bind(prism_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        if let Some((latest_version, stored_kind)) = prism_now {
            // Require current `prism.view` before exposing or replaying any stored occurrence.
            if !can_view_prism(tx, principal, prism_id).await {
                return Ok(SaveOutcome::NotSaved {
                    reason: NotSavedReason::NotFound,
                    binding_key: slug,
                    kind,
                });
            }
            if artifact.from_fence {
                let requested_sha = sha256_hex(&artifact.body);
                if stored_kind != kind {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                }
                if sha != requested_sha {
                    let matches_legacy_crlf = outcome != "conflict"
                        && matches_version_normalized_body(
                            tx,
                            tenant,
                            prism_id,
                            version,
                            &artifact.body,
                        )
                        .await?;
                    let matches_pre_repair = !matches_legacy_crlf
                        && outcome != "conflict"
                        && repair_status.as_deref() == Some("repaired")
                        && matches_repaired_predecessor(
                            tx,
                            tenant,
                            prism_id,
                            repaired_from_version,
                            &artifact.body,
                        )
                        .await?;
                    if !matches_legacy_crlf && !matches_pre_repair {
                        return Err(ApiError::new(ErrorCode::InvalidRequest));
                    }
                }
            }
            if outcome == "conflict" {
                if base.truncated_blocked {
                    return Err(ApiError::new(ErrorCode::PrismAnswerTruncated));
                }
                if base.placeholder_blocked {
                    return Err(ApiError::new(ErrorCode::PrismPlaceholderUnrestored));
                }
                if !base.replace_newer || base.expected_version != Some(latest_version) {
                    return Ok(SaveOutcome::Conflict {
                        binding_key: slug,
                        prism_id,
                        latest_version,
                        kind: stored_kind,
                        base_version,
                    });
                }
                forced_target = Some((prism_id, latest_version));
                conflict_slug = Some(slug);
                conflict_base_version = Some(base_version);
            } else {
                return Ok(SaveOutcome::Saved(SavedArtifact {
                    binding_key: slug,
                    prism_id,
                    version,
                    latest_version,
                    kind: stored_kind,
                    sha256: sha,
                    ordinal,
                    base_version,
                    created_new: false,
                }));
            }
        } else {
            // Its Prism was deleted, so this card has nothing to open: new-save gates apply
            // before removing the stale occurrence or creating a replacement Prism.
            if base.truncated_blocked {
                return Err(ApiError::new(ErrorCode::PrismAnswerTruncated));
            }
            if base.placeholder_blocked {
                return Err(ApiError::new(ErrorCode::PrismPlaceholderUnrestored));
            }
            sqlx::query(
                "DELETE FROM chat_prism_occurrences \
                 WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = $4",
            )
            .bind(tenant)
            .bind(chat)
            .bind(message_id.to_string())
            .bind(ordinal)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        }
    }

    // No live saved occurrence existed under the occurrence lock; enforce new-save truncation
    // and placeholder gates before creating a new Prism or version.
    if base.truncated_blocked {
        return Err(ApiError::new(ErrorCode::PrismAnswerTruncated));
    }
    if base.placeholder_blocked {
        return Err(ApiError::new(ErrorCode::PrismPlaceholderUnrestored));
    }

    // The stored message decides eligibility, never the caller's copy of it.
    let eligibility: Option<EligibilityRow> = sqlx::query_as(
        "SELECT s.is_incognito, m.role, m.status, (m.stopped IS NOT NULL) AS stopped, \
                    m.finish_outcome, COALESCE(m.prism_draft_ordinals, '{}') \
             FROM chat_sessions s \
             LEFT JOIN chat_messages m \
               ON m.tenant_id = s.tenant_id AND m.session_id = s.id AND m.id = $4 \
             WHERE s.tenant_id = $1 AND s.id = $2 AND s.user_id = $3 AND s.deleted_at IS NULL",
    )
    .bind(tenant)
    .bind(chat)
    .bind(principal.user_id.as_uuid())
    .bind(message_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some((is_incognito, role, status, stopped, finish, draft_ordinals)) = eligibility else {
        return Ok(SaveOutcome::NotSaved {
            reason: NotSavedReason::NotFound,
            binding_key: early_key,
            kind,
        });
    };
    if is_incognito {
        return Ok(SaveOutcome::NotSaved {
            reason: NotSavedReason::Incognito,
            binding_key: early_key,
            kind,
        });
    }
    if role.as_deref() != Some("assistant") {
        return Ok(SaveOutcome::NotSaved {
            reason: NotSavedReason::NotFound,
            binding_key: early_key,
            kind,
        });
    }
    if status.as_deref() == Some("retracted")
        || stopped.unwrap_or(false)
        || finish.as_deref() == Some("failed")
        || draft_ordinals.contains(&ordinal)
    {
        return Ok(SaveOutcome::NotSaved {
            reason: NotSavedReason::IneligibleMessage,
            binding_key: early_key,
            kind,
        });
    }

    let overwrite_conflict = forced_target.is_some();
    let effective_base = overwrite_conflict.then(|| {
        let mut base = base.clone();
        let confirmed_head = forced_target.map(|(_, head)| head);
        base.replace_newer = false;
        base.expected_head = confirmed_head;
        base.confirmed_replace_version = confirmed_head;
        base
    });
    let base = effective_base.as_ref().unwrap_or(base);

    let sha = sha256_hex(&artifact.body);
    if !overwrite_conflict
        && let Some(saved) =
            saved_by_old_client(tx, tenant, chat, message_id, ordinal, &sha, &kind).await?
    {
        if !can_view_prism(tx, principal, saved.prism_id).await {
            return Ok(SaveOutcome::NotSaved {
                reason: NotSavedReason::NotFound,
                binding_key: early_key,
                kind,
            });
        }
        reconcile_legacy_binding(tx, principal, chat, &saved, &kind).await?;
        return write_occurrence(tx, principal, chat, message_id, ordinal, false, saved).await;
    }

    // A second artifact with the same id in one answer belongs to its own message only.
    let duplicate_same_id: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_prism_occurrences \
         WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal < $4 AND slug = $5)",
    )
    .bind(tenant)
    .bind(chat)
    .bind(message_id.to_string())
    .bind(ordinal)
    .bind(&raw_slug)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;

    // An explicit edit intent names the Prism itself: a single same-kind artifact
    // belongs to it even under another tag id, as the next version after the head
    // the prompt was built with (conflicting only if that head moved meanwhile).
    let explicit_target = forced_target.or_else(|| {
        match (
            base.explicit_prism_id,
            base.expected_head,
            base.explicit_kind.as_deref(),
        ) {
            (Some(target), Some(expected), Some(target_kind)) if target_kind == kind => {
                Some((target, expected))
            }
            _ => None,
        }
    });

    let mut binding_key = if let Some(slug) = conflict_slug {
        slug
    } else if artifact.unnamed || artifact.from_fence || duplicate_same_id {
        scoped_key.clone()
    } else {
        raw_slug.clone()
    };
    // Lock the candidate binding key BEFORE reading it, so two concurrent saves of an unseen
    // slug serialize on the raw binding and the second sees the first's binding under lock.
    let binding_lock_key = format!("{tenant}:{chat}:binding:{binding_key}");
    advisory_lock(tx, &binding_lock_key).await?;
    if let Some((target, expected)) = explicit_target {
        return match existing_version(
            tx,
            principal,
            chat,
            &binding_key,
            artifact,
            base,
            &sha,
            target,
            expected,
            &kind,
        )
        .await?
        {
            ExistingOutcome::Saved(mut saved) => {
                if let Some(original) = conflict_base_version {
                    saved.base_version = original;
                }
                write_occurrence(
                    tx,
                    principal,
                    chat,
                    message_id,
                    ordinal,
                    overwrite_conflict,
                    saved,
                )
                .await
            }
            ExistingOutcome::Terminal(outcome) => Ok(outcome),
            ExistingOutcome::CreateNew => Ok(SaveOutcome::NotSaved {
                reason: NotSavedReason::NotFound,
                binding_key: binding_key.clone(),
                kind: kind.clone(),
            }),
        };
    }

    let mut binding: Option<(Uuid, String, i32)> = sqlx::query_as(
        "SELECT prism_id, kind, latest_version FROM chat_prism_bindings \
         WHERE tenant_id = $1 AND chat_id = $2 AND slug = $3 FOR UPDATE",
    )
    .bind(tenant)
    .bind(chat)
    .bind(&binding_key)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;

    // A reused slug versions an existing Prism only when this turn's prompt showed it; otherwise
    // it is a new thing under a scoped key, checked under the raw binding lock so races cannot
    // sneak past the guard.
    if binding_key == raw_slug
        && let Some((bound_prism, ref bound_kind, _)) = binding
        && bound_kind == &kind
        && !is_known_prism(base, bound_prism)
    {
        binding_key = scoped_key;
        let scoped_lock_key = format!("{tenant}:{chat}:binding:{binding_key}");
        advisory_lock(tx, &scoped_lock_key).await?;
        binding = sqlx::query_as(
            "SELECT prism_id, kind, latest_version FROM chat_prism_bindings \
             WHERE tenant_id = $1 AND chat_id = $2 AND slug = $3 FOR UPDATE",
        )
        .bind(tenant)
        .bind(chat)
        .bind(&binding_key)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
    }

    let (prism_id, version, latest_version) = match binding {
        Some((bound_prism, bound_kind, bound_version)) if bound_kind == kind => {
            let expected_head = known_head_for(base, bound_prism).unwrap_or(bound_version);
            match existing_version(
                tx,
                principal,
                chat,
                &binding_key,
                artifact,
                base,
                &sha,
                bound_prism,
                expected_head,
                &kind,
            )
            .await?
            {
                ExistingOutcome::Saved(a) => {
                    return write_occurrence(
                        tx,
                        principal,
                        chat,
                        message_id,
                        ordinal,
                        overwrite_conflict,
                        a,
                    )
                    .await;
                }
                ExistingOutcome::Terminal(outcome) => return Ok(outcome),
                ExistingOutcome::CreateNew => {
                    let created = create_prism_for_artifact(
                        tx,
                        principal,
                        chat,
                        &binding_key,
                        artifact,
                        base,
                        &sha,
                    )
                    .await?;
                    (created.prism_id, created.version, created.version)
                }
            }
        }
        _ => {
            let created =
                create_prism_for_artifact(tx, principal, chat, &binding_key, artifact, base, &sha)
                    .await?;
            (created.prism_id, created.version, created.version)
        }
    };

    let saved = SavedArtifact {
        binding_key: binding_key.clone(),
        prism_id,
        version,
        latest_version,
        kind: kind.clone(),
        sha256: sha.clone(),
        ordinal,
        base_version: None,
        created_new: true,
    };
    write_occurrence(
        tx,
        principal,
        chat,
        message_id,
        ordinal,
        overwrite_conflict,
        saved,
    )
    .await
}

enum ExistingOutcome {
    Saved(SavedArtifact),
    Terminal(SaveOutcome),
    CreateNew,
}

/// The same-kind path onto an existing Prism: edit permission, the stale-head
/// conflict against `expected_head` (the head the prompt was built with, or the
/// binding's known version), and the body comparison against the current head
/// only (an older version's body is a deliberate revert, so it versions).
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per fact about the binding and its head"
)]
async fn existing_version(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    chat: Uuid,
    binding_key: &str,
    artifact: &ParsedArtifact,
    base: &ArtifactSaveBase,
    sha: &str,
    bound_prism: Uuid,
    expected_head: i32,
    kind: &str,
) -> Result<ExistingOutcome, ApiError> {
    let tenant = principal.tenant_id.as_uuid();
    let head: Option<(i32, Option<i32>, Option<Uuid>)> = sqlx::query_as(
        "SELECT latest_version, prism_current_version(tenant_id, id), design_system_id FROM prisms \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(tenant)
    .bind(bound_prism)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some((head_version, published_version, prism_design_system_id)) = head else {
        return Ok(ExistingOutcome::CreateNew);
    };
    if authorize(
        tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: "prisms".to_owned(),
            permission: "prism.edit".to_owned(),
            resource_kind: "prism".to_owned(),
            resource_id: bound_prism,
            required_level: AccessLevel::Edit,
            target_org_unit_id: None,
        },
        ErrorCode::NotFound,
    )
    .await
    .is_err()
    {
        return Ok(ExistingOutcome::Terminal(SaveOutcome::NotSaved {
            reason: NotSavedReason::Forbidden,
            binding_key: binding_key.to_owned(),
            kind: kind.to_owned(),
        }));
    }
    let shown = known_shown_for(base, bound_prism);
    let confirmed_head = base.confirmed_replace_version == Some(head_version);
    let restore_allowed = base.explicit_restore_prism_id == Some(bound_prism)
        || (base.explicit_restore && base.explicit_prism_id == Some(bound_prism));
    let stale_published = !restore_allowed
        && !confirmed_head
        && matches!((shown, published_version), (Some(shown), Some(pub_v)) if shown < pub_v);
    let expected_mismatch = base
        .expected_version
        .is_some_and(|expected| head_version != expected);
    let motion_needs_explicit_base = kind == "motion"
        && (head_version != expected_head || stale_published)
        && base.expected_version != Some(head_version);
    if expected_mismatch
        || motion_needs_explicit_base
        || ((head_version != expected_head || stale_published) && !base.replace_newer)
    {
        let base_version = if stale_published {
            shown
        } else {
            shown.or(Some(expected_head))
        };
        return Ok(ExistingOutcome::Terminal(SaveOutcome::Conflict {
            binding_key: binding_key.to_owned(),
            prism_id: bound_prism,
            latest_version: head_version,
            kind: kind.to_owned(),
            base_version,
        }));
    }
    let admitted_grants = if kind == "motion" {
        super::motion_admission::admit_existing_motion_prism(
            tx.conn(),
            tenant,
            principal.user_id.as_uuid(),
            bound_prism,
            Some(head_version),
            &artifact.body,
            Some((bound_prism, head_version)),
        )
        .await?
        .file_grants
    } else {
        Vec::new()
    };
    let head_row: Option<HeadVersionRow> = sqlx::query_as(
        "SELECT body_content, entry_file, language, design_snapshot_json FROM prism_versions \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant)
    .bind(bound_prism)
    .bind(head_version)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some((head_body, head_entry, head_language, head_snapshot)) = head_row else {
        return Err(internal());
    };
    let head_lang = parse_stored_language(head_language.as_deref());
    let inherits = artifact.kind == PrismKind::Code && !artifact.language_named;
    let language = if artifact.kind != PrismKind::Code {
        None
    } else if artifact.language_named {
        artifact.language
    } else if head_lang.is_some() {
        head_lang
    } else {
        artifact.language
    };
    let entry_file = if inherits && head_entry.is_some() {
        head_entry.clone().unwrap_or_default()
    } else {
        entry_file_for(artifact.kind, language)
    };
    let (design_system_id_update, design_snapshot) =
        effective_design_for_version(tx, base, prism_design_system_id, head_snapshot.clone())
            .await?;
    // A version is a duplicate only when body, language, entry file and design snapshot all
    // match the head; a theme- or language-only edit is a new version.
    if head_body == artifact.body
        && head_lang == language
        && head_entry.as_deref() == Some(entry_file.as_str())
        && head_snapshot == design_snapshot
    {
        upsert_binding(
            tx,
            principal,
            chat,
            binding_key,
            bound_prism,
            kind,
            head_version,
            sha,
        )
        .await?;
        return Ok(ExistingOutcome::Saved(SavedArtifact {
            binding_key: binding_key.to_owned(),
            prism_id: bound_prism,
            version: head_version,
            latest_version: head_version,
            kind: kind.to_owned(),
            sha256: sha.to_owned(),
            ordinal: artifact.ordinal,
            base_version: shown_base_version(base, bound_prism),
            created_new: false,
        }));
    }

    let new_version = head_version.checked_add(1).ok_or_else(internal)?;
    let manifest = build_manifest(
        PrismId::from_uuid(bound_prism),
        principal.tenant_id,
        u32::try_from(new_version).map_err(|_| internal())?,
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
    let created = Utc::now();
    sqlx::query(
        "INSERT INTO prism_versions \
           (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, \
            design_snapshot_json, entry_file, language, created_at, model, validation_status, origin) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 'pending', 'ai')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant)
    .bind(bound_prism)
    .bind(new_version)
    .bind(manifest.s3_object_key())
    .bind(&manifest.content_sha256)
    .bind(&artifact.body)
    .bind(design_snapshot)
    .bind(&entry_file)
    .bind(language.map(|l| l.as_str()))
    .bind(created)
    .bind(base.model.as_deref())
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    if kind == "motion" {
        agents_worker::motion::store_version_file_grants(
            tx.conn(),
            tenant,
            bound_prism,
            new_version,
            &admitted_grants,
        )
        .await
        .map_err(|_| internal())?;
    }
    sqlx::query(
        "UPDATE prisms SET latest_version = $1, updated_at = now(), \
           design_system_id = COALESCE($4, design_system_id) \
         WHERE tenant_id = $2 AND id = $3 AND latest_version < $1",
    )
    .bind(new_version)
    .bind(tenant)
    .bind(bound_prism)
    .bind(design_system_id_update)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    upsert_binding(
        tx,
        principal,
        chat,
        binding_key,
        bound_prism,
        kind,
        new_version,
        sha,
    )
    .await?;
    Ok(ExistingOutcome::Saved(SavedArtifact {
        binding_key: binding_key.to_owned(),
        prism_id: bound_prism,
        version: new_version,
        latest_version: new_version,
        kind: kind.to_owned(),
        sha256: sha.to_owned(),
        ordinal: artifact.ordinal,
        base_version: shown_base_version(base, bound_prism),
        created_new: true,
    }))
}
