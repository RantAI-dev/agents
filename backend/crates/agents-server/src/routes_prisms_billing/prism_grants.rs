//! RBAC resource grants & per-email invites for Prisms (`user`, `org_unit` group, `tenant`, and
//! external/pending `email_invite`), guarded by the five-layer RBAC evaluator.

use agents_db::DbPool;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode, TenantId, UserId};
use agents_prism::generate_public_share_token;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{Duration, Utc};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    PrismGrantDto, PrismGrantsResponse, ShareDirectoryEntryDto, ShareDirectoryResponse,
    UpsertPrismGrantRequest,
};
use super::prism_links::resolve_public_link_base;
use super::shared::{
    authenticate, authorize, prism_current_version, prism_version_exists, tenant_tx,
};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::{ApiResult, internal, invalid_field};
use crate::routes_workspace::grant_principals::describe_principal;

fn parse_level(value: &str) -> Option<AccessLevel> {
    match value {
        "view" => Some(AccessLevel::View),
        "edit" => Some(AccessLevel::Edit),
        "admin" => Some(AccessLevel::Admin),
        _ => None,
    }
}

fn parse_principal_kind(value: &str) -> Option<PrincipalKind> {
    match value {
        "user" => Some(PrincipalKind::User),
        "org_unit" => Some(PrincipalKind::OrgUnit),
        "tenant" => Some(PrincipalKind::Tenant),
        _ => None,
    }
}

fn is_valid_email(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.len() < 5 || trimmed.len() > 254 || trimmed.bytes().any(|b| b <= 32 || b == 127) {
        return false;
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local.len() <= 64
        && !domain.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

fn authz_req(user: UserId, id: Uuid, permission: &str, level: AccessLevel) -> AuthzRequest {
    AuthzRequest {
        user_id: user,
        feature_key: "prisms".to_owned(),
        permission: format!("prism.{permission}"),
        resource_kind: "prism".to_owned(),
        resource_id: id,
        required_level: level,
        target_org_unit_id: None,
    }
}

/// Optional async email dispatch when `RANTAI_RESEND_API_KEY` is configured.
fn dispatch_invite_email_async(to_email: String, prism_title: String, invite_url: String) {
    let Ok(api_key) = std::env::var("RANTAI_RESEND_API_KEY") else {
        return;
    };
    if api_key.trim().is_empty() {
        return;
    }
    let from = std::env::var("RANTAI_MAIL_FROM")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "RantAI <no-reply@rantai.local>".to_owned());
    tokio::spawn(async move {
        let client = reqwest::Client::new();
        let safe_title = crate::escape_html(&prism_title);
        let safe_url = crate::escape_html(&invite_url);
        let payload = serde_json::json!({
            "from": from,
            "to": [to_email],
            "subject": format!("Shared with you: {prism_title}"),
            "html": format!(
                "<p>You have been invited to view <strong>{safe_title}</strong> on RantAI.</p>\
                 <p><a href=\"{safe_url}\">Open Prism</a></p>"
            ),
        });
        let _ = client
            .post("https://api.resend.com/emails")
            .bearer_auth(api_key)
            .json(&payload)
            .send()
            .await;
    });
}

/// Auto-claims any pending `prism_email_invites` for `email` when that user signs into `tenant_id`.
///
/// Locks each target `prisms` row (`FOR UPDATE`, in deterministic `prism_id` order) before
/// revalidating the pending invite and upserting the grant, and never downgrades a stronger
/// existing direct grant (e.g. direct `'edit'` or `'admin'` is preserved when claiming a `'view'`
/// invite).
pub async fn claim_pending_prism_invites(
    pool: &DbPool,
    tenant_id: TenantId,
    user_id: UserId,
    email: &str,
) {
    let Ok(mut tx) = pool.begin_tenant(tenant_id, Some(user_id)).await else {
        return;
    };
    let tenant_uuid = tenant_id.as_uuid();
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, prism_id FROM prism_email_invites \
         WHERE tenant_id = $1 AND status = 'pending' AND expires_at > now() \
           AND lower(email) = lower($2) \
         ORDER BY prism_id ASC, id ASC",
    )
    .bind(tenant_uuid)
    .bind(email)
    .fetch_all(tx.conn())
    .await
    .unwrap_or_default();

    for (invite_id, prism_id) in rows {
        // Lock the Prism row first so invite claiming strictly serializes with grant edits,
        // revocations, and `store_repaired` publication.
        let prism_live: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM prisms \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .fetch_optional(tx.conn())
        .await
        .ok()
        .flatten();
        if prism_live.is_none() {
            continue;
        }
        // Revalidate the pending invite under the Prism lock using `clock_timestamp()` (not
        // transaction-start `now()`) so an invite that expired while waiting on the lock is
        // rejected.
        let level_str: Option<String> = sqlx::query_scalar(
            "SELECT access_level FROM prism_email_invites \
             WHERE tenant_id = $1 AND id = $2 AND prism_id = $3 \
               AND status = 'pending' AND expires_at > clock_timestamp() \
               AND lower(email) = lower($4) \
             FOR UPDATE",
        )
        .bind(tenant_uuid)
        .bind(invite_id)
        .bind(prism_id)
        .bind(email)
        .fetch_optional(tx.conn())
        .await
        .ok()
        .flatten();
        let Some(level) = level_str.as_deref().and_then(parse_level) else {
            continue;
        };
        let level_label = match level {
            AccessLevel::View => "view",
            AccessLevel::Edit => "edit",
            AccessLevel::Admin => "admin",
        };
        // Insert or upgrade the user's grant while preserving any stronger existing grant.
        let granted = sqlx::query(
            "INSERT INTO resource_grants \
               (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
             VALUES ($1, $2, 'prism', $3, 'user', $4, $5) \
             ON CONFLICT (tenant_id, resource_kind, resource_id, principal_kind, principal_id) \
             DO UPDATE SET access_level = CASE \
               WHEN (CASE resource_grants.access_level WHEN 'admin' THEN 3 WHEN 'edit' THEN 2 ELSE 1 END) \
                  >= (CASE EXCLUDED.access_level WHEN 'admin' THEN 3 WHEN 'edit' THEN 2 ELSE 1 END) \
               THEN resource_grants.access_level \
               ELSE EXCLUDED.access_level \
             END",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(user_id.as_uuid())
        .bind(level_label)
        .execute(tx.conn())
        .await
        .is_ok();
        if granted {
            let _ = sqlx::query(
                "UPDATE prism_email_invites SET status = 'accepted', updated_at = now() \
                 WHERE tenant_id = $1 AND id = $2 AND status = 'pending'",
            )
            .bind(tenant_uuid)
            .bind(invite_id)
            .execute(tx.conn())
            .await;
        }
    }
    let _ = tx.commit().await;
}

/// Chooses the immutable version an email invite shows: the requested one when this Prism has it,
/// otherwise the same default public links use.
async fn resolve_email_invite_version(
    tx: &mut agents_db::TenantTx<'_>,
    tenant_id: Uuid,
    prism_id: Uuid,
    requested: Option<i32>,
) -> Result<i32, ApiError> {
    let kind: Option<String> = sqlx::query_scalar(
        "SELECT kind FROM prisms WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let version = if let Some(version) = requested {
        let exists = version >= 1 && prism_version_exists(tx, tenant_id, prism_id, version).await?;
        if !exists {
            return Err(invalid_field(
                "/version",
                "not_found",
                "This Prism has no such version.",
            ));
        }
        version
    } else {
        prism_current_version(tx, tenant_id, prism_id)
            .await?
            .ok_or_else(|| {
                ApiError::new(ErrorCode::Conflict)
                    .message("This Prism has no published version to invite to yet.")
            })?
    };
    if kind.as_deref() == Some("motion") {
        super::motion_admission::require_eligible_version(tx.conn(), tenant_id, prism_id, version)
            .await?;
    }
    Ok(version)
}

async fn resolve_principal_info(
    tx: &mut agents_db::TenantTx<'_>,
    kind: &str,
    principal_id: Uuid,
) -> Result<(String, Option<String>), ApiError> {
    let known = match parse_principal_kind(kind) {
        Some(kind) => describe_principal(tx, kind, principal_id).await?,
        None => None,
    };
    Ok(known.map_or_else(
        || (principal_id.to_string(), None),
        |principal| (principal.label, principal.email),
    ))
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/share-directory", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ShareDirectoryResponse), (status = 401), (status = 404))
)]
async fn list_share_directory(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "share", AccessLevel::Admin),
            ErrorCode::NotFound,
        )
        .await?;
        let tenant_uuid = principal.tenant_id.as_uuid();
        let users: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT u.id, u.display_name, u.email FROM users u \
             JOIN tenant_memberships tm ON tm.user_id = u.id \
             WHERE tm.tenant_id = $1 AND tm.status = 'active' \
             ORDER BY u.display_name ASC, u.email ASC LIMIT 200",
        )
        .bind(tenant_uuid)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let units: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, name FROM org_units WHERE tenant_id = $1 ORDER BY name ASC LIMIT 200",
        )
        .bind(tenant_uuid)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        let mut data = Vec::with_capacity(users.len() + units.len());
        for (uid, display_name, email) in users {
            let label = if display_name.trim().is_empty() {
                email.clone()
            } else {
                display_name
            };
            data.push(ShareDirectoryEntryDto {
                kind: "user".to_owned(),
                id: uid,
                label,
                secondary: Some(email),
            });
        }
        for (unit_id, name) in units {
            data.push(ShareDirectoryEntryDto {
                kind: "org_unit".to_owned(),
                id: unit_id,
                label: name,
                secondary: Some("Group".to_owned()),
            });
        }
        Ok(Json(ShareDirectoryResponse { data }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/grants", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = PrismGrantsResponse), (status = 401), (status = 404))
)]
async fn list_prism_grants(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &authz_req(principal.user_id, id, "view", AccessLevel::View),
            ErrorCode::NotFound,
        )
        .await?;
        let owner_user_id: Uuid = sqlx::query_scalar(
            "SELECT owner_user_id FROM prisms WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

        type Row = (String, Uuid, String);
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT principal_kind, principal_id, access_level FROM resource_grants \
             WHERE tenant_id = $1 AND resource_kind = 'prism' AND resource_id = $2 \
             ORDER BY principal_kind, principal_id",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;

        let mut data = Vec::with_capacity(rows.len());
        for (kind, principal_id, access_level) in rows {
            let (label, email) =
                resolve_principal_info(&mut tx, &kind, principal_id)
                    .await?;
            data.push(PrismGrantDto {
                is_owner: kind == "user" && principal_id == owner_user_id,
                principal_kind: kind,
                principal_id,
                access_level,
                label,
                email,
                status: Some("active".to_owned()),
                invite_url: None,
            });
        }

        let invites: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT id, email, access_level FROM prism_email_invites \
             WHERE tenant_id = $1 AND prism_id = $2 AND status = 'pending' AND expires_at > now() \
             ORDER BY created_at DESC",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;

        for (inv_id, email, access_level) in invites {
            data.push(PrismGrantDto {
                is_owner: false,
                principal_kind: "email_invite".to_owned(),
                principal_id: inv_id,
                access_level,
                label: email.clone(),
                email: Some(email),
                status: Some("pending".to_owned()),
                invite_url: None,
            });
        }

        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(PrismGrantsResponse {
            owner_user_id,
            tenant_id: principal.tenant_id.as_uuid(),
            data,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/prisms/{id}/grants", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpsertPrismGrantRequest,
    responses(
        (status = 200, body = PrismGrantDto),
        (status = 400, description = "Invalid principal, email, or access level"),
        (status = 401),
        (status = 404)
    )
)]
async fn upsert_prism_grant(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UpsertPrismGrantRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let Some(level) = parse_level(&body.access_level) else {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        };
        let mut tx = tenant_tx(&state, &principal).await?;
        let share_req = authz_req(principal.user_id, id, "share", AccessLevel::Admin);
        authorize(&mut tx, &share_req, ErrorCode::NotFound).await?;
        // Lock the Prism row so grant edits strictly serialize with concurrent revocations and
        // `store_repaired` publication transactions, then re-verify authorization under the lock.
        let prism_row: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT owner_user_id, title FROM prisms \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((owner_user_id, prism_title)) = prism_row else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        authorize(&mut tx, &share_req, ErrorCode::NotFound).await?;
        let tenant_uuid = principal.tenant_id.as_uuid();

        // Update role and version on an existing pending email invite.
        if body.principal_kind == "email_invite" {
            let Some(invite_id) = body.principal_id else {
                return Err(ApiError::new(ErrorCode::InvalidRequest));
            };
            let invite_version =
                resolve_email_invite_version(&mut tx, tenant_uuid, id, body.version).await?;
            let email: Option<String> = sqlx::query_scalar(
                "UPDATE prism_email_invites \
                 SET access_level = $3, version = $4, updated_at = now() \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $5 AND status = 'pending' \
                 RETURNING email",
            )
            .bind(tenant_uuid)
            .bind(id)
            .bind(&body.access_level)
            .bind(invite_version)
            .bind(invite_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            let Some(email) = email else {
                return Err(ApiError::new(ErrorCode::NotFound));
            };
            tx.commit().await.map_err(|_| internal())?;
            return Ok(Json(PrismGrantDto {
                is_owner: false,
                principal_kind: "email_invite".to_owned(),
                principal_id: invite_id,
                access_level: body.access_level,
                label: email.clone(),
                email: Some(email),
                status: Some("pending".to_owned()),
                invite_url: None,
            })
            .into_response());
        }

        let Some(kind) = parse_principal_kind(&body.principal_kind) else {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        };

        // Email invite path: grant immediately if member exists in tenant, otherwise create a
        // durable pending email invite with a personal hashed `/s/invite/{token}` link.
        if kind == PrincipalKind::User
            && body.principal_id.is_none()
            && let Some(raw_email) = body.email.as_deref()
        {
            let email = raw_email.trim().to_ascii_lowercase();
            if !is_valid_email(&email) {
                return Err(ApiError::new(ErrorCode::InvalidRequest));
            }
            let existing_member: Option<Uuid> = sqlx::query_scalar(
                "SELECT u.id FROM users u \
                 JOIN tenant_memberships tm ON tm.user_id = u.id \
                 WHERE tm.tenant_id = $1 AND tm.status = 'active' AND lower(u.email) = $2 \
                 LIMIT 1",
            )
            .bind(tenant_uuid)
            .bind(&email)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;

            if existing_member.is_none() {
                let invite_version =
                    resolve_email_invite_version(&mut tx, tenant_uuid, id, body.version).await?;
                let (token, hash) = generate_public_share_token();
                let expires_at = Utc::now() + Duration::days(14);
                let existing_inv: Option<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM prism_email_invites \
                     WHERE tenant_id = $1 AND prism_id = $2 AND status = 'pending' AND lower(email) = $3",
                )
                .bind(tenant_uuid)
                .bind(id)
                .bind(&email)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;

                let invite_id = if let Some(eid) = existing_inv {
                    sqlx::query(
                        "UPDATE prism_email_invites \
                         SET access_level = $3, token_hash = $4, version = $5, expires_at = $6, updated_at = now() \
                         WHERE tenant_id = $1 AND id = $2",
                    )
                    .bind(tenant_uuid)
                    .bind(eid)
                    .bind(&body.access_level)
                    .bind(hash.as_slice())
                    .bind(invite_version)
                    .bind(expires_at)
                    .execute(tx.conn())
                    .await
                    .map_err(|_| internal())?;
                    eid
                } else {
                    let nid = Uuid::now_v7();
                    sqlx::query(
                        "INSERT INTO prism_email_invites \
                           (id, tenant_id, prism_id, email, access_level, invited_by_user_id, token_hash, version, expires_at) \
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                    )
                    .bind(nid)
                    .bind(tenant_uuid)
                    .bind(id)
                    .bind(&email)
                    .bind(&body.access_level)
                    .bind(principal.user_id.as_uuid())
                    .bind(hash.as_slice())
                    .bind(invite_version)
                    .bind(expires_at)
                    .execute(tx.conn())
                    .await
                    .map_err(|_| internal())?;
                    nid
                };

                AuditStore::record(
                    &mut tx,
                    &AuditRecordInput {
                        actor_user_id: Some(principal.user_id),
                        action: "prism.email_invite.created".to_owned(),
                        resource_kind: "prism".to_owned(),
                        resource_id: Some(id),
                        outcome: AuditOutcome::Allowed,
                        ip_addr: None,
                        request_id: req_id.clone(),
                        metadata: serde_json::json!({
                            "inviteId": invite_id,
                            "email": email,
                            "accessLevel": body.access_level,
                        }),
                    },
                )
                .await
                .map_err(|_| internal())?;
                tx.commit().await.map_err(|_| internal())?;

                let base = resolve_public_link_base(&state, &headers);
                let invite_url = format!("{base}/s/invite/{token}");
                dispatch_invite_email_async(email.clone(), prism_title, invite_url.clone());

                return Ok(Json(PrismGrantDto {
                    is_owner: false,
                    principal_kind: "email_invite".to_owned(),
                    principal_id: invite_id,
                    access_level: body.access_level,
                    label: email.clone(),
                    email: Some(email),
                    status: Some("pending".to_owned()),
                    invite_url: Some(invite_url),
                })
                .into_response());
            }
        }

        let target_id = match kind {
            PrincipalKind::Tenant => {
                if let Some(pid) = body.principal_id
                    && pid != tenant_uuid
                {
                    return Err(ApiError::new(ErrorCode::NotFound));
                }
                tenant_uuid
            }
            PrincipalKind::OrgUnit => {
                let Some(unit_id) = body.principal_id else {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                };
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM org_units WHERE id = $1 AND tenant_id = $2)",
                )
                .bind(unit_id)
                .bind(tenant_uuid)
                .fetch_one(tx.conn())
                .await
                .map_err(|_| internal())?;
                if !exists {
                    return Err(ApiError::new(ErrorCode::NotFound));
                }
                unit_id
            }
            PrincipalKind::User => {
                if let Some(uid) = body.principal_id {
                    let member: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM tenant_memberships \
                         WHERE tenant_id = $1 AND user_id = $2 AND status = 'active')",
                    )
                    .bind(tenant_uuid)
                    .bind(uid)
                    .fetch_one(tx.conn())
                    .await
                    .map_err(|_| internal())?;
                    if !member {
                        return Err(ApiError::new(ErrorCode::NotFound));
                    }
                    uid
                } else if let Some(email) = body.email.as_deref().map(str::trim)
                    && !email.is_empty()
                {
                    let found: Option<Uuid> = sqlx::query_scalar(
                        "SELECT u.id FROM users u \
                         JOIN tenant_memberships tm ON tm.user_id = u.id \
                         WHERE tm.tenant_id = $1 AND tm.status = 'active' AND lower(u.email) = lower($2) \
                         LIMIT 1",
                    )
                    .bind(tenant_uuid)
                    .bind(email)
                    .fetch_optional(tx.conn())
                    .await
                    .map_err(|_| internal())?;
                    found.ok_or_else(|| ApiError::new(ErrorCode::NotFound))?
                } else {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                }
            }
        };

        if kind == PrincipalKind::User && target_id == owner_user_id && level != AccessLevel::Admin
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }

        RbacStore::upsert_resource_grant(&mut tx, "prism", id, kind, target_id, level)
            .await
            .map_err(|_| internal())?;
        let (label, email) =
            resolve_principal_info(&mut tx, &body.principal_kind, target_id).await?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "prism.grant.upserted".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: req_id.clone(),
                metadata: serde_json::json!({
                    "principalKind": body.principal_kind,
                    "principalId": target_id,
                    "accessLevel": body.access_level,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        if let Some(member_email) = email.clone()
            && target_id != principal.user_id.as_uuid()
        {
            let base = resolve_public_link_base(&state, &headers);
            dispatch_invite_email_async(
                member_email,
                prism_title,
                format!("{base}/prisms/{id}"),
            );
        }

        Ok(Json(PrismGrantDto {
            is_owner: kind == PrincipalKind::User && target_id == owner_user_id,
            principal_kind: body.principal_kind,
            principal_id: target_id,
            access_level: body.access_level,
            label,
            email,
            status: Some("active".to_owned()),
            invite_url: None,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete, path = "/v1/prisms/{id}/grants/{principalId}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("principalId" = Uuid, Path)),
    responses((status = 204), (status = 400), (status = 401), (status = 404))
)]
async fn delete_prism_grant(
    State(state): State<AppState>,
    Path((id, principal_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let share_req = authz_req(principal.user_id, id, "share", AccessLevel::Admin);
        authorize(&mut tx, &share_req, ErrorCode::NotFound).await?;
        // Lock the Prism row so grant revocations strictly serialize with concurrent revocations
        // and `store_repaired` publication transactions, then re-verify authorization under the
        // lock.
        let owner: Option<Uuid> = sqlx::query_scalar(
            "SELECT owner_user_id FROM prisms \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(owner) = owner else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        authorize(&mut tx, &share_req, ErrorCode::NotFound).await?;
        if owner == principal_id {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let deleted = sqlx::query(
            "DELETE FROM resource_grants WHERE tenant_id = $1 AND resource_kind = 'prism' \
             AND resource_id = $2 AND principal_id = $3",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(principal_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;

        let revoked_invite = if deleted.rows_affected() == 0 {
            sqlx::query(
                "UPDATE prism_email_invites SET status = 'revoked', updated_at = now() \
                 WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND status = 'pending'",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(id)
            .bind(principal_id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?
            .rows_affected()
        } else {
            0
        };
        if deleted.rows_affected() == 0 && revoked_invite == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: "prism.grant.revoked".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: req_id.clone(),
                metadata: serde_json::json!({ "principalId": principal_id }),
            },
        )
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_share_directory))
        .routes(routes!(list_prism_grants, upsert_prism_grant))
        .routes(routes!(delete_prism_grant))
}
