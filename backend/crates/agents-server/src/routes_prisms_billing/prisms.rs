//! Prism CRUD, immutable versions, and 256-bit public share links.

use agents_db::rbac::{AccessLevel, AuthzRequest, OrgUnitStore, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, PrismId, format_iso_utc};
use agents_prism::patching::apply_data_rid_patches;
use agents_prism::{PrismKind, build_manifest};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::dto::{
    CreatePrismRequest, CreatePrismVersionRequest, PrismDetailDto, PrismDto, PrismListQuery,
    PrismVersionDto, PrismsPage, UpdatePrismRequest,
};
use super::prism_sync::resolve_design_snapshot;
use super::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::workspace_features::{WorkspaceFeature, require_member_feature};

pub(super) use super::prism_save_helpers::{parse_prism_kind, prism_kind_str};

type VersionListRow = (
    Uuid,
    i32,
    String,
    String,
    DateTime<Utc>,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<DateTime<Utc>>,
    Option<String>,
    Option<serde_json::Value>,
    Option<String>,
);
type HeadVersionRow = (
    String,
    Option<String>,
    Option<String>,
    Option<serde_json::Value>,
);

#[derive(sqlx::FromRow)]
struct PrismRow {
    id: Uuid,
    owner_user_id: Uuid,
    kind: String,
    title: String,
    latest_version: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    design_system_id: Option<Uuid>,
    current_version: Option<i32>,
    validation_status: Option<String>,
    validation_diagnostics: Option<String>,
    validation_checked_at: Option<DateTime<Utc>>,
    repair_status: Option<String>,
}

fn prism_dto_from_row(row: PrismRow, viewer: Uuid) -> PrismDto {
    PrismDto {
        id: row.id,
        kind: row.kind,
        title: row.title,
        latest_version: row.latest_version,
        published_version: row.current_version,
        created_at: format_iso_utc(row.created_at),
        updated_at: Some(format_iso_utc(row.updated_at)),
        design_system_id: row.design_system_id,
        owned_by_me: row.owner_user_id == viewer,
        current_version: row.current_version,
        validation_status: super::prism_validate::effective_status(
            row.validation_status.as_deref(),
            row.validation_checked_at,
            Utc::now(),
        )
        .to_owned(),
        validation_diagnostics: super::prism_validate::parse_diagnostics(
            row.validation_diagnostics.as_deref(),
        ),
        repair_status: row.repair_status,
    }
}

/// SQL fragment joining the shown (current) version's check state onto a `prisms` alias `p`.
const CURRENT_VERSION_COLUMNS: &str = "prism_current_version(p.tenant_id, p.id) AS current_version, \
     cv.validation_status, cv.validation_diagnostics, cv.validation_checked_at, cv.repair_status";
const CURRENT_VERSION_JOIN: &str = "LEFT JOIN prism_versions cv \
     ON cv.tenant_id = p.tenant_id AND cv.prism_id = p.id \
     AND cv.version = prism_current_version(p.tenant_id, p.id)";

#[utoipa::path(
    get,
    path = "/v1/prisms",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("cursor" = Option<Uuid>, Query, description = "Keyset cursor (last prism id)"),
        ("limit" = Option<i64>, Query, description = "Page size, capped at 200"),
        ("q" = Option<String>, Query, description = "Optional server-side search query on Prism title")
    ),
    responses(
        (status = 200, description = "Granted prisms in the caller's tenant", body = PrismsPage),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_prisms(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<PrismListQuery>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let search_q = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(120).collect::<String>());
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let units = match OrgUnitStore::user_org_unit_ancestors(&mut tx, principal.user_id).await {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let rows: Vec<PrismRow> = match sqlx::query_as(&format!(
        "SELECT p.id, p.owner_user_id, p.kind, p.title, p.latest_version, p.created_at, p.updated_at, p.design_system_id, \
                {CURRENT_VERSION_COLUMNS} \
         FROM prisms p {CURRENT_VERSION_JOIN} \
         WHERE p.tenant_id = $1 AND p.deleted_at IS NULL \
           AND ($2::uuid IS NULL OR p.id < $2::uuid) \
           AND ($6::text IS NULL OR p.title ILIKE ('%' || $6 || '%') \
                OR to_tsvector('simple', p.title) @@ plainto_tsquery('simple', $6)) \
           AND EXISTS ( \
             SELECT 1 FROM resource_grants g \
             WHERE g.tenant_id = $1 AND g.resource_kind = 'prism' AND g.resource_id = p.id \
               AND ((g.principal_kind = 'user' AND g.principal_id = $3) \
                    OR (g.principal_kind = 'tenant' AND g.principal_id = g.tenant_id) \
                    OR (g.principal_kind = 'org_unit' AND g.principal_id = ANY($4))) \
           ) \
         ORDER BY p.id DESC LIMIT $5",
    ))
    .bind(principal.tenant_id.as_uuid())
    .bind(query.cursor)
    .bind(principal.user_id.as_uuid())
    .bind(units)
    .bind(limit)
    .bind(search_q)
    .fetch_all(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let next_cursor = if i64::try_from(rows.len()).unwrap_or_default() == limit {
        rows.last().map(|row| row.id)
    } else {
        None
    };
    let viewer = principal.user_id.as_uuid();
    let data = rows
        .into_iter()
        .map(|row| prism_dto_from_row(row, viewer))
        .collect();
    match tx.commit().await {
        Ok(()) => Json(PrismsPage { data, next_cursor }).into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    post,
    path = "/v1/prisms",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CreatePrismRequest,
    responses(
        (status = 200, description = "Prism and its immutable version 1", body = PrismDto),
        (status = 400, description = "Invalid manifest or title"),
        (status = 401, description = "Authentication required")
    )
)]
async fn create_prism(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreatePrismRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    if body.kind == PrismKind::Motion
        && let Err(err) = super::motion_gate::require_motion_capability(
            agents_worker::motion::MotionCapability::Authoring,
            principal.tenant_id,
        )
    {
        return err.into_response(&req_id);
    }
    if body.title.trim().is_empty() || body.title.chars().count() > 200 {
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    }
    let stored_body = body.body_content.clone().unwrap_or_default();
    if let Err(err) = super::prism_save_helpers::validate_motion_body(body.kind, &stored_body) {
        return err.into_response(&req_id);
    }
    if body.kind == PrismKind::Code
        && let Err(err) =
            super::prism_save::check_language_conflict(&body.entry_file, body.language)
    {
        return err.into_response(&req_id);
    }
    let stored_language = if body.kind == PrismKind::Code {
        body.language
            .or_else(|| super::prism_save::language_from_entry(&body.entry_file))
    } else {
        None
    };
    let prism_uuid = Uuid::now_v7();
    let mut files = body.files.clone();
    super::prism_save::set_entry_file_metadata(
        body.kind,
        &body.entry_file,
        &stored_body,
        &mut files,
    );
    let manifest = match build_manifest(
        PrismId::from_uuid(prism_uuid),
        principal.tenant_id,
        1,
        body.kind,
        body.entry_file.clone(),
        files,
    ) {
        Ok(value) => value,
        Err(err) => return ApiError::from(err).into_response(&req_id),
    };
    if manifest.files.is_empty() {
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    }
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    if let Err(err) =
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Prisms).await
    {
        return err.into_response(&req_id);
    }
    let (design_system_id, design_snapshot) =
        match resolve_design_snapshot(&mut tx, body.design_system_id).await {
            Ok(v) => v,
            Err(err) => return err.into_response(&req_id),
        };
    let created = Utc::now();
    let inserted: Option<DateTime<Utc>> = match sqlx::query_scalar(
        "INSERT INTO prisms \
           (id, tenant_id, owner_user_id, kind, title, design_system_id, latest_version, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, 1, $7, $7) RETURNING created_at",
    )
    .bind(prism_uuid)
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .bind(prism_kind_str(body.kind))
    .bind(body.title.trim())
    .bind(design_system_id)
    .bind(created)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if inserted.is_none() {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    if sqlx::query(
        "INSERT INTO prism_versions \
           (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, \
            design_snapshot_json, entry_file, language, saved_by_person, validation_status, origin) \
         VALUES ($1, $2, $3, 1, $4, $5, $6, $7, $8, $9, true, 'pending', 'person')",
    )
    .bind(Uuid::now_v7())
    .bind(principal.tenant_id.as_uuid())
    .bind(prism_uuid)
    .bind(manifest.s3_object_key())
    .bind(&manifest.content_sha256)
    .bind(&stored_body)
    .bind(design_snapshot)
    .bind(&manifest.entry_file)
    .bind(stored_language.map(|l| l.as_str()))
    .execute(tx.conn())
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    if RbacStore::upsert_resource_grant(
        &mut tx,
        "prism",
        prism_uuid,
        PrincipalKind::User,
        principal.user_id.as_uuid(),
        AccessLevel::Admin,
    )
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    if tx.commit().await.is_err() {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    if body.kind == PrismKind::Motion {
        super::prism_motion_post::after_motion_version_saved(
            &state,
            principal.tenant_id.as_uuid(),
            prism_uuid,
            1,
        )
        .await;
    }
    // The save is committed; a Studio save always becomes current, diagnostics included.
    let view = super::prism_validate::validate_and_store(&state, &principal, prism_uuid, 1, None)
        .await
        .ok();
    Json(PrismDto {
        id: prism_uuid,
        kind: prism_kind_str(body.kind).to_owned(),
        title: body.title.trim().to_owned(),
        latest_version: 1,
        published_version: view.as_ref().and_then(|v| v.current_version).or(Some(1)),
        created_at: format_iso_utc(created),
        updated_at: Some(format_iso_utc(created)),
        design_system_id,
        owned_by_me: true,
        current_version: view.as_ref().and_then(|v| v.current_version).or(Some(1)),
        validation_status: view
            .as_ref()
            .map_or_else(|| "unchecked".to_owned(), |v| v.validation_status.clone()),
        validation_diagnostics: view
            .as_ref()
            .map_or_else(Vec::new, |v| v.validation_diagnostics.clone()),
        repair_status: view.and_then(|v| v.repair_status),
    })
    .into_response()
}

#[utoipa::path(
    get,
    path = "/v1/prisms/{id}",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Prism UUID v7")),
    responses(
        (status = 200, description = "Prism and its immutable versions", body = PrismDetailDto),
        (status = 404, description = "Missing, ungranted, or cross-tenant prism"),
        (status = 401, description = "Authentication required")
    )
)]
async fn get_prism(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let row: Option<PrismRow> = match sqlx::query_as(&format!(
        "SELECT p.id, p.owner_user_id, p.kind, p.title, p.latest_version, p.created_at, p.updated_at, p.design_system_id, \
                {CURRENT_VERSION_COLUMNS} \
         FROM prisms p {CURRENT_VERSION_JOIN} \
         WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
    ))
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some(prism_row) = row else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };
    if authorize(
        &mut tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: "prisms".to_owned(),
            permission: "prism.view".to_owned(),
            resource_kind: "prism".to_owned(),
            resource_id: id,
            required_level: AccessLevel::View,
            target_org_unit_id: None,
        },
        ErrorCode::NotFound,
    )
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    let version_rows: Vec<VersionListRow> = match sqlx::query_as(
        "SELECT id, version, manifest_object_key, content_sha256, created_at, body_content, \
                entry_file, language, validation_status, validation_diagnostics, \
                validation_checked_at, repair_status, design_snapshot_json, model \
         FROM prism_versions WHERE tenant_id = $1 AND prism_id = $2 ORDER BY version DESC",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .fetch_all(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let versions = version_rows
        .into_iter()
        .map(
            |(
                vid,
                version,
                key,
                sha,
                at,
                body_content,
                entry_file,
                language,
                validation_status,
                validation_diagnostics,
                validation_checked_at,
                repair_status,
                design_snapshot,
                model,
            )| PrismVersionDto {
                id: vid,
                version,
                manifest_object_key: key,
                content_sha256: sha,
                body_content,
                created_at: format_iso_utc(at),
                entry_file,
                language,
                validation_status: super::prism_validate::effective_status(
                    validation_status.as_deref(),
                    validation_checked_at,
                    Utc::now(),
                )
                .to_owned(),
                validation_diagnostics: super::prism_validate::parse_diagnostics(
                    validation_diagnostics.as_deref(),
                ),
                repair_status,
                resolved_theme: agents_sandbox::ResolvedDesignPalette::from_snapshot(
                    design_snapshot.as_ref(),
                )
                .to_var_map(),
                model,
            },
        )
        .collect();
    match tx.commit().await {
        Ok(()) => Json(PrismDetailDto {
            prism: prism_dto_from_row(prism_row, principal.user_id.as_uuid()),
            versions,
        })
        .into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

/// The body a new version stores, decided without trusting the caller: `patch` and
/// `bodyContent` are alternatives, never both, and a patch always applies to the stored base.
/// `stored` is the latest version's body read under the prism row lock (empty when no patch).
fn version_content(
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

#[utoipa::path(
    post,
    path = "/v1/prisms/{id}/versions",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Prism UUID v7")),
    request_body = CreatePrismVersionRequest,
    responses(
        (status = 200, description = "New immutable prism version", body = PrismVersionDto),
        (status = 400, description = "Invalid manifest or patch"),
        (status = 404, description = "Missing, ungranted, or cross-tenant prism")
    )
)]
async fn create_prism_version(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreatePrismVersionRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let row: Option<(String, i32, Option<Uuid>)> = match sqlx::query_as(
        "SELECT kind, latest_version, design_system_id FROM prisms \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some((kind, latest_version, current_ds_id)) = row else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };
    if authorize(
        &mut tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: "prisms".to_owned(),
            permission: "prism.edit".to_owned(),
            resource_kind: "prism".to_owned(),
            resource_id: id,
            required_level: AccessLevel::Edit,
            target_org_unit_id: None,
        },
        ErrorCode::NotFound,
    )
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    let Some(kind) = parse_prism_kind(&kind) else {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    };
    if let Some(expected) = body.expected_base_version
        && expected != latest_version
    {
        return ApiError::new(ErrorCode::PrismConflict)
            .details(serde_json::json!({ "latestVersion": latest_version }))
            .into_response(&req_id);
    }
    // The base version under the prism row lock: its body is the only patch base, and its entry
    // file, language and design snapshot are what a version without them inherits.
    let head_row: Option<HeadVersionRow> = match sqlx::query_as(
        "SELECT body_content, entry_file, language, design_snapshot_json FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .bind(latest_version)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let (head_body, head_entry, head_language, head_snapshot) = head_row.unwrap_or_default();
    let head_lang = super::prism_save::parse_stored_language(head_language.as_deref());
    let entry_file = if let Some(entry) = body.entry_file.clone() {
        entry
    } else if kind == PrismKind::Code {
        match head_entry.clone() {
            Some(entry) => match (
                body.language,
                super::prism_save::language_from_entry(&entry),
            ) {
                (Some(named), Some(by_entry)) if named != by_entry => {
                    super::prism_save::entry_file_for(kind, Some(named))
                }
                _ => entry,
            },
            None => {
                let code_lang = body.language.unwrap_or_else(|| {
                    agents_sandbox::artifact_tags::infer_language(
                        body.body_content.as_deref().unwrap_or(&head_body),
                    )
                });
                super::prism_save::entry_file_for(kind, Some(code_lang))
            }
        }
    } else {
        head_entry.unwrap_or_else(|| match kind {
            PrismKind::Html => "index.html".to_owned(),
            PrismKind::React => "App.tsx".to_owned(),
            PrismKind::Svg => "graphic.svg".to_owned(),
            PrismKind::Mermaid => "diagram.mmd".to_owned(),
            PrismKind::Deck => "deck.json".to_owned(),
            PrismKind::Motion => "motion.json".to_owned(),
            PrismKind::Markdown => "document.md".to_owned(),
            PrismKind::Code => super::prism_save::entry_file_for(kind, None),
        })
    };
    if kind == PrismKind::Code
        && let Err(err) = super::prism_save::check_language_conflict(&entry_file, body.language)
    {
        return err.into_response(&req_id);
    }
    let stored_language = if kind != PrismKind::Code {
        None
    } else {
        body.language
            .or_else(|| super::prism_save::language_from_entry(&entry_file))
            .or(head_lang)
            .or_else(|| {
                Some(agents_sandbox::artifact_tags::infer_language(
                    body.body_content.as_deref().unwrap_or(&head_body),
                ))
            })
    };
    let files_nonempty = body.files.as_ref().is_some_and(|files| !files.is_empty());
    let mut files = body.files.unwrap_or_default();
    let body_content = if let Some(operations) = body.operations.as_deref() {
        if kind != PrismKind::Motion
            || body.body_content.is_some()
            || body.patch.is_some()
            || files_nonempty
            || body.expected_base_version != Some(latest_version)
        {
            return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
        }
        let approved = body.approved_operations.as_deref().unwrap_or(&[]);
        match super::motion_direct::resolve_direct_operations(
            tx.conn(),
            principal.tenant_id.as_uuid(),
            latest_version,
            &head_body,
            operations,
            approved,
        )
        .await
        {
            Ok(candidate) => Some(candidate),
            Err(err) => return err.into_response(&req_id),
        }
    } else {
        let stored_body: Option<String> = body.patch.is_some().then_some(head_body.clone());
        let resolved_body = match version_content(
            body.patch.as_deref(),
            body.body_content.as_deref(),
            body.base_html.as_deref(),
            stored_body.as_deref().unwrap_or(""),
        ) {
            Ok(value) => value,
            Err(code) => return ApiError::new(code).into_response(&req_id),
        };
        if body.patch.is_some() || body.body_content.is_some() {
            Some(resolved_body)
        } else {
            None
        }
    };
    // The entry file's size and hash are computed here from the text that will be stored, never
    // trusted from a caller-supplied file entry describing the same path.
    if let Some(content) = body_content.as_deref() {
        super::prism_save::set_entry_file_metadata(kind, &entry_file, content, &mut files);
    }
    if files.is_empty() {
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    }
    let Some(version) = latest_version.checked_add(1) else {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    };
    let Ok(version_u32) = u32::try_from(version) else {
        return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id);
    };
    let manifest = match build_manifest(
        PrismId::from_uuid(id),
        principal.tenant_id,
        version_u32,
        kind,
        entry_file,
        files,
    ) {
        Ok(value) => value,
        Err(err) => return ApiError::from(err).into_response(&req_id),
    };
    // A text-only edit keeps the pinned snapshot; only a different design system or an explicit
    // refresh resolves new tokens.
    let design_snapshot = match body.design_system_id {
        Some(ds_id) if body.refresh_design || current_ds_id != Some(ds_id) => {
            match resolve_design_snapshot(&mut tx, Some(ds_id)).await {
                Ok((_, snapshot)) => snapshot,
                Err(err) => return err.into_response(&req_id),
            }
        }
        Some(_) => head_snapshot,
        None if body.refresh_design => match current_ds_id {
            Some(ds_id) => match resolve_design_snapshot(&mut tx, Some(ds_id)).await {
                Ok((_, snapshot)) => snapshot,
                Err(err) => return err.into_response(&req_id),
            },
            None => head_snapshot,
        },
        None => head_snapshot,
    };
    let body_content = body_content.unwrap_or_default();
    if let Err(err) = super::prism_save_helpers::validate_motion_body(kind, &body_content) {
        return err.into_response(&req_id);
    }
    let resolved_theme =
        agents_sandbox::ResolvedDesignPalette::from_snapshot(design_snapshot.as_ref()).to_var_map();
    let version_id = Uuid::now_v7();
    let created = Utc::now();
    let response_entry = manifest.entry_file.clone();
    let origin = body
        .origin
        .unwrap_or(super::dto::PrismVersionOrigin::Person);
    let stored_model = body
        .model
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned);
    if sqlx::query(
        "INSERT INTO prism_versions \
           (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, created_at, \
            body_content, design_snapshot_json, entry_file, language, saved_by_person, \
            validation_status, origin, model) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 'pending', $13, $14)",
    )
    .bind(version_id)
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .bind(version)
    .bind(manifest.s3_object_key())
    .bind(&manifest.content_sha256)
    .bind(created)
    .bind(&body_content)
    .bind(design_snapshot)
    .bind(&response_entry)
    .bind(stored_language.map(|l| l.as_str()))
    .bind(origin.saved_by_person())
    .bind(origin.as_str())
    .bind(stored_model.as_deref())
    .execute(tx.conn())
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Conflict).into_response(&req_id);
    }
    if sqlx::query(
        "UPDATE prisms SET latest_version = $1, updated_at = now(), \
           design_system_id = COALESCE($4, design_system_id) \
         WHERE tenant_id = $2 AND id = $3 AND latest_version < $1",
    )
    .bind(version)
    .bind(principal.tenant_id.as_uuid())
    .bind(id)
    .bind(body.design_system_id)
    .execute(tx.conn())
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    if tx.commit().await.is_err() {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    if kind == PrismKind::Motion {
        super::prism_motion_post::after_motion_version_saved(
            &state,
            principal.tenant_id.as_uuid(),
            id,
            version,
        )
        .await;
    }
    // Committed first, then checked with no transaction open. A Studio save always becomes
    // current; its diagnostics still come back on this version.
    let view = super::prism_validate::validate_and_store(&state, &principal, id, version, None)
        .await
        .ok();
    Json(PrismVersionDto {
        id: version_id,
        version,
        manifest_object_key: manifest.s3_object_key(),
        content_sha256: manifest.content_sha256,
        body_content,
        created_at: format_iso_utc(created),
        entry_file: Some(response_entry),
        language: stored_language.map(|l| l.as_str().to_owned()),
        validation_status: view
            .as_ref()
            .map_or_else(|| "unchecked".to_owned(), |v| v.validation_status.clone()),
        validation_diagnostics: view
            .as_ref()
            .map_or_else(Vec::new, |v| v.validation_diagnostics.clone()),
        repair_status: view.and_then(|v| v.repair_status),
        resolved_theme,
        model: stored_model,
    })
    .into_response()
}

type UpdatedPrismRow = (
    Uuid,
    String,
    String,
    i32,
    DateTime<Utc>,
    Option<DateTime<Utc>>,
    Option<Uuid>,
    Uuid,
);

#[utoipa::path(
    patch, path = "/v1/prisms/{id}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpdatePrismRequest,
    responses((status = 200, body = PrismDto), (status = 400), (status = 401), (status = 404))
)]
async fn update_prism(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpdatePrismRequest>,
) -> Response {
    let result: Result<_, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let title = body.title.trim();
        if title.is_empty() || title.chars().count() > 200 {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Prisms).await?;
        let req = resource_request(
            principal.user_id,
            "prisms",
            "prism",
            id,
            "edit",
            AccessLevel::Edit,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;
        let row: Option<UpdatedPrismRow> = sqlx::query_as(
            "UPDATE prisms SET title = $3, updated_at = now() \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL \
             RETURNING id, kind, title, latest_version, created_at, updated_at, design_system_id, owner_user_id",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(title)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let Some((pid, kind, saved_title, latest_version, created_at, updated_at, ds_id, owner_uid)) =
            row
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        type ViewRow = (
            Option<i32>,
            Option<String>,
            Option<String>,
            Option<DateTime<Utc>>,
            Option<String>,
        );
        let view_row: Option<ViewRow> =
            sqlx::query_as(&format!(
                "SELECT {CURRENT_VERSION_COLUMNS} FROM prisms p {CURRENT_VERSION_JOIN} \
                 WHERE p.tenant_id = $1 AND p.id = $2",
            ))
            .bind(principal.tenant_id.as_uuid())
            .bind(pid)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let (current_version, v_status, v_diag, v_at, repair_status) =
            view_row.unwrap_or((None, None, None, None, None));
        Ok(Json(PrismDto {
            id: pid,
            kind,
            title: saved_title,
            latest_version,
            published_version: current_version,
            created_at: format_iso_utc(created_at),
            updated_at: updated_at.map(format_iso_utc),
            design_system_id: ds_id,
            owned_by_me: owner_uid == principal.user_id.as_uuid(),
            current_version,
            validation_status: super::prism_validate::effective_status(
                v_status.as_deref(),
                v_at,
                Utc::now(),
            )
            .to_owned(),
            validation_diagnostics: super::prism_validate::parse_diagnostics(v_diag.as_deref()),
            repair_status,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/prisms/{id}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 204, description = "Prism soft-deleted"), (status = 404, description = "Prism not found"))
)]
async fn delete_prism(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: Result<_, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Prisms).await?;
        let req = resource_request(principal.user_id, "prisms", "prism", id, "delete", AccessLevel::Admin);
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;
        let updated = sqlx::query("UPDATE prisms SET deleted_at = now(), updated_at = now() WHERE id = $1 AND deleted_at IS NULL")
            .bind(id)
            .execute(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if updated.rows_affected() == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        tx.commit().await.map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }.await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_prisms))
        .routes(routes!(create_prism))
        .routes(routes!(get_prism))
        .routes(routes!(update_prism))
        .routes(routes!(create_prism_version))
        .routes(routes!(delete_prism))
        .merge(super::prism_grants::router())
        .merge(super::prism_links::router())
        .merge(super::prism_runtime::router())
        .merge(super::prism_sync::router())
}

#[cfg(test)]
mod tests {
    use super::version_content;
    use agents_kernel::ErrorCode;
    use agents_prism::patching::RidPatchOp;

    fn patch() -> Vec<RidPatchOp> {
        vec![RidPatchOp {
            rid: "title".to_owned(),
            replace_inner_html: "<em>new</em>".to_owned(),
        }]
    }

    const STORED: &str = "<main><h1 data-rid=\"title\">old</h1></main>";

    #[test]
    fn patch_and_body_content_together_are_rejected() {
        assert_eq!(
            version_content(Some(&patch()), Some(STORED), None, STORED,),
            Err(ErrorCode::InvalidRequest)
        );
        // Either one alone is valid input.
        assert_eq!(
            version_content(Some(&patch()), None, None, STORED),
            Ok("<main><h1 data-rid=\"title\"><em>new</em></h1></main>".to_owned())
        );
        assert_eq!(
            version_content(None, Some("<p>hi</p>"), None, STORED),
            Ok("<p>hi</p>".to_owned())
        );
    }

    #[test]
    fn a_patch_base_that_differs_from_the_stored_text_is_rejected() {
        assert_eq!(
            version_content(
                Some(&patch()),
                None,
                Some("<main>someone else's base</main>"),
                STORED,
            ),
            Err(ErrorCode::Conflict)
        );
        // Repeating the stored text, or naming no base at all, patches the stored text.
        assert_eq!(
            version_content(Some(&patch()), None, Some(STORED), STORED),
            Ok("<main><h1 data-rid=\"title\"><em>new</em></h1></main>".to_owned())
        );
        assert_eq!(
            version_content(Some(&patch()), None, None, STORED),
            Ok("<main><h1 data-rid=\"title\"><em>new</em></h1></main>".to_owned())
        );
    }
}
