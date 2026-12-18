//! Wave 2 Prism endpoints: version-pinned Duplicate/Remix (fresh ownership, zero inherited share
//! links), durable server-side Chat <-> Prism artifact bindings, and Design System snapshot helper.

use std::collections::HashSet;
use std::sync::Arc;

use agents_db::TenantTx;
use agents_db::rbac::{AccessLevel, AuthzRequest, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, PrismId, format_iso_utc};
use agents_mcp::jcs::sha256_hex;
use agents_prism::{ManifestFileEntry, PrismKind, build_manifest};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::types::Json as Jsonb;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::dto::{
    ChatPrismBindingDto, ChatPrismOccurrenceDto, ChatPrismRegistryDto, DuplicatePrismRequest,
    PrismDto, SaveChatPrismRequest, SaveChatPrismResponse,
};
use super::prism_save::{
    ArtifactSaveBase, KnownPrism, NotSavedReason, SaveOutcome, save_answer_artifact,
};
use super::prism_save_helpers::normalize_line_endings;
use super::prisms::{parse_prism_kind, prism_kind_str};
use super::shared::{authenticate, authorize, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::{PrismIntent, StoredRequestContext};
use agents_sandbox::artifact_tags::{default_title, fence_artifact, parse_answer_artifacts};

type BindingRow = (
    String,
    Uuid,
    String,
    i32,
    String,
    Option<i32>,
    Option<i32>,
    Option<String>,
    Option<String>,
    Option<chrono::DateTime<chrono::Utc>>,
    Option<String>,
);
type OccurrenceRow = (
    String,
    i32,
    String,
    Uuid,
    i32,
    String,
    Option<i32>,
    Option<String>,
    Option<String>,
    Option<chrono::DateTime<chrono::Utc>>,
    Option<String>,
    String,
    Option<i32>,
);
type SaveMessageRow = (
    String,
    String,
    bool,
    Option<String>,
    String,
    Vec<i32>,
    Option<String>,
    i64,
);
type DuplicateVersionRow = (
    String,
    Option<Value>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    bool,
);

/// Loads a tenant-scoped Design System into a self-contained immutable snapshot JSON for a version.
pub(super) async fn resolve_design_snapshot(
    tx: &mut TenantTx<'_>,
    design_system_id: Option<Uuid>,
) -> Result<(Option<Uuid>, Option<Value>), ApiError> {
    let Some(ds_id) = design_system_id else {
        return Ok((None, None));
    };
    let row: Option<(String, Value, String)> = sqlx::query_as(
        "SELECT name, tokens_json, design_rules_md FROM design_systems WHERE id = $1",
    )
    .bind(ds_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let Some((name, tokens_json, rules_markdown)) = row else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    Ok((
        Some(ds_id),
        Some(json!({
            "id": ds_id,
            "name": name,
            "tokensJson": tokens_json,
            "rulesMarkdown": rules_markdown,
        })),
    ))
}

#[utoipa::path(
    post,
    path = "/v1/prisms/{id}/duplicate",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Source Prism UUID v7")),
    request_body = DuplicatePrismRequest,
    responses(
        (status = 200, description = "New owned Prism cloned from source version with zero inherited share links", body = PrismDto),
        (status = 404, description = "Missing, ungranted, or cross-tenant prism/version")
    )
)]
async fn duplicate_prism(
    State(state): State<AppState>,
    Path(source_id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<DuplicatePrismRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let req_id = request_id::current();
    let body = match super::motion_body::parse_json(payload) {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &AuthzRequest {
                user_id: principal.user_id,
                feature_key: "prisms".to_owned(),
                permission: "prism.view".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: source_id,
                required_level: AccessLevel::View,
                target_org_unit_id: None,
            },
            ErrorCode::NotFound,
        )
        .await?;

        let source_row: Option<(String, String, Option<i32>, Option<Uuid>)> = sqlx::query_as(
            "SELECT kind, title, prism_current_version(tenant_id, id), design_system_id \
             FROM prisms WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(source_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let Some((kind_str, source_title, published_version, design_system_id)) = source_row else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let Some(kind) = parse_prism_kind(&kind_str) else {
            return Err(ApiError::new(ErrorCode::Internal));
        };
        let target_version = match body.version {
            Some(version) => version,
            None => published_version.ok_or_else(|| {
                ApiError::new(ErrorCode::Conflict)
                    .message("This Prism has no published version to duplicate yet.")
            })?,
        };
        if target_version < 1 {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }

        let ver_row: Option<DuplicateVersionRow> =
            sqlx::query_as(
                "SELECT body_content, design_snapshot_json, entry_file, language, \
                        validation_status, validation_diagnostics, repair_status, origin, \
                        saved_by_person \
                 FROM prism_versions \
                 WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
            )
        .bind(principal.tenant_id.as_uuid())
        .bind(source_id)
        .bind(target_version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let Some((
            body_content,
            design_snapshot,
            source_entry,
            source_language,
            source_validation_status,
            source_validation_diagnostics,
            source_repair_status,
            source_origin,
            source_saved_by_person,
        )) = ver_row
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };

        let new_title = body
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("{source_title} (Copy)"));
        if new_title.chars().count() > 200 {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }

        let admitted_grants = if kind == PrismKind::Motion {
            let admitted = super::motion_admission::admit_new_motion_prism(
                tx.conn(),
                principal.tenant_id.as_uuid(),
                principal.user_id.as_uuid(),
                &body_content,
                Some((source_id, target_version)),
            )
            .await?;
            super::motion_admission::require_eligible_version(
                tx.conn(),
                principal.tenant_id.as_uuid(),
                source_id,
                target_version,
            )
            .await?;
            admitted.file_grants
        } else {
            super::prism_save_helpers::validate_motion_body(kind, &body_content)?;
            Vec::new()
        };
        let new_id = Uuid::now_v7();
        let (default_entry, content_type) = match kind {
            PrismKind::Html => ("index.html", "text/html"),
            PrismKind::React => ("App.tsx", "text/tsx"),
            PrismKind::Svg => ("image.svg", "image/svg+xml"),
            PrismKind::Mermaid => ("diagram.mmd", "text/vnd.mermaid"),
            PrismKind::Deck => ("deck.json", "application/json"),
            PrismKind::Motion => ("motion.json", "application/json"),
            PrismKind::Markdown => ("README.md", "text/markdown"),
            PrismKind::Code => ("main.py", "text/plain"),
        };
        let entry_file = source_entry.unwrap_or_else(|| default_entry.to_owned());
        let manifest = build_manifest(
            PrismId::from_uuid(new_id),
            principal.tenant_id,
            1,
            kind,
            entry_file.to_owned(),
            vec![ManifestFileEntry {
                path: entry_file.to_owned(),
                content_type: content_type.to_owned(),
                size_bytes: u64::try_from(body_content.len()).unwrap_or_default(),
                sha256_hex: sha256_hex(&body_content),
            }],
        )
        .map_err(ApiError::from)?;

        let created = Utc::now();
        sqlx::query(
            "INSERT INTO prisms \
               (id, tenant_id, owner_user_id, kind, title, design_system_id, latest_version, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, 1, $7, $7)",
        )
        .bind(new_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(prism_kind_str(kind))
        .bind(&new_title)
        .bind(design_system_id)
        .bind(created)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, \
                design_snapshot_json, created_at, entry_file, language, validation_status, \
                validation_diagnostics, repair_status, origin, saved_by_person) \
             VALUES ($1, $2, $3, 1, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
        )
        .bind(Uuid::now_v7())
        .bind(principal.tenant_id.as_uuid())
        .bind(new_id)
        .bind(manifest.s3_object_key())
        .bind(&manifest.content_sha256)
        .bind(&body_content)
        .bind(design_snapshot.as_ref())
        .bind(created)
        .bind(&entry_file)
        .bind(source_language)
        .bind(&source_validation_status)
        .bind(&source_validation_diagnostics)
        .bind(&source_repair_status)
        .bind(&source_origin)
        .bind(source_saved_by_person)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        super::motion_version_identity::persist_version_identity(
            tx.conn(),
            kind == PrismKind::Motion,
            principal.tenant_id.as_uuid(),
            new_id,
            1,
            &manifest.content_sha256,
            design_snapshot.as_ref(),
        )
        .await?;
        if kind == PrismKind::Motion {
            agents_worker::motion::store_version_file_grants(
                tx.conn(),
                principal.tenant_id.as_uuid(),
                new_id,
                1,
                &admitted_grants,
            )
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        }
        crate::routes_assets::pins::resolve_and_pin_version_assets(
            &mut tx,
            &principal,
            &crate::routes_assets::pins::VersionPinRequest {
                prism_id: new_id,
                version: 1,
                chat_id: None,
                run_id: None,
                message_id: None,
                base_prism_id: Some(source_id),
                base_version: Some(target_version),
                selected_handles: Vec::new(),
                require_source_access_for_base: true,
            },
        )
        .await?;

        RbacStore::upsert_resource_grant(
            &mut tx,
            "prism",
            new_id,
            PrincipalKind::User,
            principal.user_id.as_uuid(),
            AccessLevel::Admin,
        )
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let published_version: Option<i32> =
            sqlx::query_scalar("SELECT prism_current_version($1, $2)")
                .bind(principal.tenant_id.as_uuid())
                .bind(new_id)
                .fetch_one(tx.conn())
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if kind == PrismKind::Motion {
            super::prism_motion_post::after_motion_version_saved(
                &state,
                principal.tenant_id.as_uuid(),
                new_id,
                1,
            )
            .await;
        }
        let created_iso = format_iso_utc(created);
        Ok(Json(PrismDto {
            id: new_id,
            kind: prism_kind_str(kind).to_owned(),
            title: new_title,
            latest_version: 1,
            published_version,
            created_at: created_iso.clone(),
            updated_at: Some(created_iso),
            design_system_id,
            owned_by_me: true,
            current_version: published_version,
            validation_status: super::prism_validate::effective_status(
                source_validation_status.as_deref(),
                None,
                Utc::now(),
            )
            .to_owned(),
            validation_diagnostics: super::prism_validate::parse_diagnostics(
                source_validation_diagnostics.as_deref(),
            ),
            repair_status: source_repair_status,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get,
    path = "/v1/chats/{id}/prisms",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Chat session UUID v7")),
    responses(
        (status = 200, description = "Durable slug and message-occurrence bindings for this chat", body = ChatPrismRegistryDto),
        (status = 404, description = "Missing or unauthorized chat")
    )
)]
async fn get_chat_prism_registry(
    State(state): State<AppState>,
    Path(chat_id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let owns_chat: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM chat_sessions \
             WHERE tenant_id = $1 AND id = $2 AND user_id = $3 AND deleted_at IS NULL)",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(chat_id)
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if !owns_chat {
            return Err(ApiError::new(ErrorCode::NotFound));
        }

        let binding_rows: Vec<BindingRow> = sqlx::query_as(
            "SELECT b.slug, b.prism_id, b.kind, b.latest_version, b.latest_sha256, \
                        CASE WHEN p.deleted_at IS NULL THEN p.latest_version END AS head_version, \
                        prism_current_version(p.tenant_id, p.id), v.validation_status, v.validation_diagnostics, \
                        v.validation_checked_at, \
                        (SELECT CASE WHEN o.repair_status = 'repairing' AND o.repair_claimed_at < now() - interval '15 minutes' \
                             THEN 'failed' ELSE o.repair_status END FROM chat_prism_occurrences o \
                         WHERE o.tenant_id = b.tenant_id AND o.chat_id = b.chat_id AND o.slug = b.slug \
                         ORDER BY o.created_at DESC LIMIT 1) AS repair_status \
             FROM chat_prism_bindings b \
             LEFT JOIN prisms p ON p.tenant_id = b.tenant_id AND p.id = b.prism_id \
             LEFT JOIN prism_versions v ON v.tenant_id = b.tenant_id AND v.prism_id = b.prism_id \
               AND v.version = COALESCE(prism_current_version(p.tenant_id, p.id), p.latest_version) \
             WHERE b.tenant_id = $1 AND b.chat_id = $2 \
             ORDER BY b.updated_at DESC",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(chat_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let occ_rows: Vec<OccurrenceRow> = sqlx::query_as(
            "SELECT o.message_id, o.ordinal, o.slug, o.prism_id, o.version, o.content_sha256, \
                        CASE WHEN p.deleted_at IS NULL THEN p.latest_version END AS head_version, \
                        v.validation_status, v.validation_diagnostics, v.validation_checked_at, \
                        CASE WHEN o.repair_status = 'repairing' AND o.repair_claimed_at < now() - interval '15 minutes' \
                             THEN 'failed' ELSE o.repair_status END, \
                        o.outcome, o.base_version \
             FROM chat_prism_occurrences o \
             LEFT JOIN prisms p ON p.tenant_id = o.tenant_id AND p.id = o.prism_id \
             LEFT JOIN prism_versions v ON v.tenant_id = o.tenant_id AND v.prism_id = o.prism_id \
               AND v.version = o.version \
             WHERE o.tenant_id = $1 AND o.chat_id = $2 \
             ORDER BY o.created_at ASC, o.ordinal ASC",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(chat_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        // Require current `prism.view` before returning any Prism metadata or validation
        // diagnostics in the chat registry; revoked or inaccessible Prisms stay opaque.
        let mut candidate_prisms: HashSet<Uuid> = HashSet::new();
        for row in &binding_rows {
            candidate_prisms.insert(row.1);
        }
        for row in &occ_rows {
            candidate_prisms.insert(row.3);
        }
        let mut viewable_prisms: HashSet<Uuid> = HashSet::new();
        for prism_id in candidate_prisms {
            let req = AuthzRequest {
                user_id: principal.user_id,
                feature_key: "prisms".to_owned(),
                permission: "prism.view".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: prism_id,
                required_level: AccessLevel::View,
                target_org_unit_id: None,
            };
            if authorize(&mut tx, &req, ErrorCode::NotFound).await.is_ok() {
                viewable_prisms.insert(prism_id);
            }
        }

        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        Ok(Json(ChatPrismRegistryDto {
            bindings: binding_rows
                .into_iter()
                .map(
                    |(
                        slug,
                        prism_id,
                        kind,
                        latest_version,
                        latest_sha256,
                        head_version,
                        current_version,
                        v_status,
                        v_diag,
                        v_at,
                        repair_status,
                    )| {
                        let allowed = viewable_prisms.contains(&prism_id);
                        let head_version = allowed.then_some(head_version).flatten();
                        let current_version = allowed.then_some(current_version).flatten();
                        let status = match head_version {
                            None => "failed",
                            Some(head) if head != latest_version => "conflict",
                            Some(_) => "saved",
                        }
                        .to_owned();
                        ChatPrismBindingDto {
                            binding_key: slug.clone(),
                            slug,
                            prism_id,
                            kind,
                            latest_version,
                            latest_sha256,
                            status,
                            current_version,
                            validation_status: if allowed {
                                super::prism_validate::effective_status(
                                    v_status.as_deref(),
                                    v_at,
                                    Utc::now(),
                                )
                            } else {
                                "unchecked"
                            }
                            .to_owned(),
                            validation_diagnostics: if allowed {
                                super::prism_validate::parse_diagnostics(v_diag.as_deref())
                            } else {
                                Vec::new()
                            },
                            repair_status: allowed.then_some(repair_status).flatten(),
                        }
                    },
                )
                .collect(),
            occurrences: occ_rows
                .into_iter()
                .map(
                    |(
                        message_id,
                        ordinal,
                        slug,
                        prism_id,
                        version,
                        content_sha256,
                        head_version,
                        v_status,
                        v_diag,
                        v_at,
                        repair_status,
                        outcome,
                        base_version,
                    )| {
                        let allowed = viewable_prisms.contains(&prism_id);
                        let head_version = allowed.then_some(head_version).flatten();
                        ChatPrismOccurrenceDto {
                            binding_key: slug.clone(),
                            status: if head_version.is_some() {
                                "saved".to_owned()
                            } else {
                                "failed".to_owned()
                            },
                            outcome,
                            base_version,
                            message_id,
                            ordinal,
                            slug,
                            prism_id,
                            version,
                            content_sha256,
                            validation_status: if allowed {
                                super::prism_validate::effective_status(
                                    v_status.as_deref(),
                                    v_at,
                                    Utc::now(),
                                )
                            } else {
                                "unchecked"
                            }
                            .to_owned(),
                            validation_diagnostics: if allowed {
                                super::prism_validate::parse_diagnostics(v_diag.as_deref())
                            } else {
                                Vec::new()
                            },
                            repair_status: allowed.then_some(repair_status).flatten(),
                        }
                    },
                )
                .collect(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post,
    path = "/v1/chats/{id}/prisms/save",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Chat session UUID v7")),
    request_body = SaveChatPrismRequest,
    responses(
        (status = 200, description = "The stored occurrence and the Prism's latest version", body = SaveChatPrismResponse),
        (status = 400, description = "A fence body that does not occur in the stored message, or no closed artifact at this ordinal"),
        (status = 403, description = "No prism.edit on the bound Prism"),
        (status = 404, description = "Missing or unauthorized chat or message"),
        (status = 409, description = "The Prism moved past this chat's version; error.details names prismId and latestVersion")
    )
)]
async fn save_chat_prism(
    State(state): State<AppState>,
    Path(chat_id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<SaveChatPrismRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let req_id = request_id::current();
    let body = match super::motion_body::parse_json(payload) {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let result: Result<Response, ApiError> = async {
        if body.ordinal < 0 {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        // Lock the chat session row `FOR UPDATE` first (matching `turn_store` and `prism_repair`)
        // so manual saves, follow-up turns, and background repair publications serialize on the
        // session before touching `chat_prism_bindings` or `prisms`.
        let chat_row: Option<(bool,)> = sqlx::query_as(
            "SELECT is_incognito FROM chat_sessions \
             WHERE tenant_id = $1 AND id = $2 AND user_id = $3 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(chat_id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let Some((is_incognito,)) = chat_row else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if is_incognito {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let message_row: Option<SaveMessageRow> = sqlx::query_as(
            "SELECT role, status, (stopped IS NOT NULL) AS stopped, finish_outcome, \
                    content #>> '{}'::text[] AS content, prism_draft_ordinals, model, seq \
             FROM chat_messages \
             WHERE tenant_id = $1 AND session_id = $2 AND id = $3",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(chat_id)
        .bind(body.message_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let Some((
            role,
            status,
            stopped,
            finish,
            content,
            draft_ordinals,
            generation_model,
            message_seq,
        )) = message_row
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if role != "assistant"
            || status == "retracted"
            || stopped
            || finish.as_deref() == Some("failed")
        {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        if draft_ordinals.contains(&body.ordinal) {
            return Err(ApiError::new(ErrorCode::PrismDraftNotSaved));
        }

        // Defer truncation and placeholder gating into `save_answer_artifact` under the
        // occurrence lock so replay vs. new-save eligibility is a single atomic decision (even if
        // a previously saved Prism is deleted concurrently).
        let truncated_blocked = finish.as_deref() == Some("truncated") && !body.keep_incomplete;

        let (artifact, artifact_total) = match &body.fence {
            Some(fence) => {
                let normalized_content = normalize_line_endings(&content);
                let normalized_body = normalize_line_endings(&fence.body);
                if normalized_body.trim().is_empty()
                    || !normalized_content.contains(normalized_body.as_str())
                {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                }
                (
                    fence_artifact(
                        fence.kind,
                        fence.language,
                        &fence.title,
                        &normalized_body,
                        body.ordinal,
                    ),
                    1usize,
                )
            }
            None => {
                let parsed = parse_answer_artifacts(&content);
                let total = parsed
                    .iter()
                    .filter(|a| a.saveable && !draft_ordinals.contains(&a.ordinal))
                    .count();
                match parsed.into_iter().find(|a| a.ordinal == body.ordinal) {
                    Some(mut found) => {
                        if found.title.trim().is_empty() {
                            found.title = default_title(found.kind).to_owned();
                        }
                        (found, total)
                    }
                    None => return Err(ApiError::new(ErrorCode::NotFound)),
                }
            }
        };

        let ai_policy = agents_db::ai_policy::AiPolicyStore::get(&mut tx)
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let rules = crate::routes_workspace::chat_guard::compiled_policy(
            &state,
            principal.tenant_id,
            &ai_policy,
        )
        .map_err(|()| ApiError::new(ErrorCode::Internal))?;
        let placeholder_blocked =
            agents_guard::mentions_placeholder(&artifact.body, &rules.entity_names());
        let repair_policy: Option<Arc<agents_guard::CompiledPolicy>> = Some(rules);

        let origin_context: Option<Option<Jsonb<StoredRequestContext>>> = sqlx::query_scalar(
            "SELECT request_context FROM chat_messages \
             WHERE tenant_id = $1 AND session_id = $2 AND seq < $3 AND role = 'user' \
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(chat_id)
        .bind(message_seq)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let origin_context = origin_context.flatten().map(|value| value.0);
        let mut base = ArtifactSaveBase {
            replace_newer: body.replace_newer,
            expected_version: body.expected_version,
            design_system_id: body.design_system_id,
            refresh_design: body.refresh_design,
            model: generation_model.or_else(|| Some(state.llm_default_model.as_ref().to_owned())),
            truncated_blocked,
            placeholder_blocked,
            ..ArtifactSaveBase::default()
        };
        if let Some(ctx) = &origin_context {
            if base.design_system_id.is_none()
                || (base.design_system_id == ctx.design_system_id && !base.refresh_design)
            {
                if base.design_system_id.is_none() {
                    base.design_system_id = ctx.design_system_id;
                }
                base.design_snapshot = ctx.design_snapshot.clone();
            }
            if let Some(PrismIntent::Edit(edit)) = &ctx.prism_intent
                && edit.restore
                && !artifact.from_fence
                && artifact_total == 1
            {
                let edit_kind: Option<String> = sqlx::query_scalar(
                    "SELECT kind FROM prisms \
                     WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
                )
                .bind(principal.tenant_id.as_uuid())
                .bind(edit.prism_id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
                if edit_kind.as_deref() == Some(prism_kind_str(artifact.kind)) {
                    base.explicit_restore_prism_id = Some(edit.prism_id);
                }
            }
            if let Some(stored_known) = &ctx.known_prisms {
                base.known_prisms = Some(
                    stored_known
                        .iter()
                        .map(|entry| KnownPrism {
                            prism_id: entry.prism_id,
                            shown_version: entry.shown_version,
                            head_version: entry.head_version,
                        })
                        .collect(),
                );
            } else {
                let mut known: Vec<KnownPrism> = Vec::new();
                if let Some(PrismIntent::Edit(edit)) = &ctx.prism_intent {
                    known.push(KnownPrism {
                        prism_id: edit.prism_id,
                        shown_version: Some(edit.version),
                        head_version: None,
                    });
                }
                for reference in &ctx.prism_refs {
                    known.push(KnownPrism {
                        prism_id: reference.prism_id,
                        shown_version: reference.version,
                        head_version: reference.version,
                    });
                }
                if let Some(focus) = &ctx.focus_prism {
                    known.push(KnownPrism {
                        prism_id: focus.prism_id,
                        shown_version: focus.version,
                        head_version: focus.version,
                    });
                }
                base.known_prisms = Some(known);
            }
        }
        let outcome = save_answer_artifact(
            &mut tx,
            &principal,
            chat_id,
            body.message_id,
            body.ordinal,
            &artifact,
            &base,
        )
        .await?;
        match outcome {
            SaveOutcome::Saved(saved) => {
                tx.commit()
                    .await
                    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
                if saved.created_new && saved.kind == "motion" {
                    super::prism_motion_post::after_motion_version_saved(
                        &state,
                        principal.tenant_id.as_uuid(),
                        saved.prism_id,
                        saved.version,
                    )
                    .await;
                }
                // Committed. A new AI version is queued as pending and checked/repair-once by
                // the same detached pass as a turn; a replay only reports what is stored.
                let view = if saved.created_new {
                    let check = super::prism_validate::PendingPrismCheck {
                        chat_id,
                        message_id: body.message_id.to_string(),
                        ordinal: body.ordinal,
                        prism_id: saved.prism_id,
                        version: saved.version,
                    };
                    let current_version = super::prism_validate::version_view(
                        &state,
                        &principal,
                        saved.prism_id,
                        saved.version,
                    )
                    .await
                    .ok()
                    .and_then(|v| v.current_version);
                    if let Some(policy) = repair_policy {
                        tokio::spawn(super::prism_repair::run_checks(
                            state.clone(),
                            principal,
                            vec![check],
                            policy,
                        ));
                    }
                    Some(("pending".to_owned(), Vec::new(), None, current_version))
                } else {
                    let view = super::prism_validate::version_view(
                        &state,
                        &principal,
                        saved.prism_id,
                        saved.version,
                    )
                    .await
                    .ok();
                    view.map(|v| {
                        (
                            v.validation_status,
                            v.validation_diagnostics,
                            v.repair_status,
                            v.current_version,
                        )
                    })
                };
                let (validation_status, validation_diagnostics, repair_status, current_version) =
                    match view {
                        Some(values) => values,
                        None => ("unchecked".to_owned(), Vec::new(), None, None),
                    };
                Ok(Json(SaveChatPrismResponse {
                    binding_key: saved.binding_key.clone(),
                    latest_version: saved.latest_version,
                    prism_id: saved.prism_id,
                    kind: saved.kind.clone(),
                    validation_status: validation_status.clone(),
                    validation_diagnostics: validation_diagnostics.clone(),
                    repair_status: repair_status.clone(),
                    current_version,
                    occurrence: ChatPrismOccurrenceDto {
                        message_id: body.message_id.to_string(),
                        ordinal: body.ordinal,
                        slug: saved.binding_key.clone(),
                        binding_key: saved.binding_key,
                        prism_id: saved.prism_id,
                        version: saved.version,
                        content_sha256: saved.sha256,
                        status: "saved".to_owned(),
                        outcome: "saved".to_owned(),
                        base_version: saved.base_version,
                        validation_status,
                        validation_diagnostics,
                        repair_status,
                    },
                })
                .into_response())
            }
            SaveOutcome::Conflict {
                prism_id,
                latest_version,
                ..
            } => Err(ApiError::new(ErrorCode::PrismConflict)
                .details(json!({ "prismId": prism_id, "latestVersion": latest_version }))),
            SaveOutcome::NotSaved { reason, .. } => Err(match reason {
                NotSavedReason::Forbidden => ApiError::new(ErrorCode::PermissionDenied),
                NotSavedReason::EmptyBody | NotSavedReason::Incomplete => {
                    ApiError::new(ErrorCode::InvalidRequest)
                }
                NotSavedReason::Incognito
                | NotSavedReason::IneligibleMessage
                | NotSavedReason::NotFound => ApiError::new(ErrorCode::NotFound),
            }),
        }
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(duplicate_prism))
        .routes(routes!(get_chat_prism_registry))
        .routes(routes!(save_chat_prism))
        .layer(axum::extract::DefaultBodyLimit::max(
            super::motion_body::MOTION_JSON_BODY_LIMIT,
        ))
}
