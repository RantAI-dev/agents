//! Shared comment helpers for member and invite handlers.

use std::collections::HashMap;

use agents_kernel::{ApiError, ErrorCode};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::dto::{PrismCommentDto, PrismCommentPlacementDto};
use super::idempotency;
use super::prism_comment_store::{
    CommentRecord, comment_dto, fetch_comment, fetch_placements, fetch_replies,
    project_invite_records, sanitize_invite_placement,
};

pub(crate) const MAX_COMMENT_BODY: usize = 4000;
pub(crate) const DEFAULT_ROOT_PAGE: i64 = 100;
pub(crate) const MAX_ROOT_PAGE: i64 = 300;

pub(crate) fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

pub(crate) fn parse_anchor_kind(raw: Option<&str>) -> Result<&'static str, ApiError> {
    match raw.map(str::trim) {
        None | Some("") | Some("general") => Ok("general"),
        Some("element") => Ok("element"),
        Some("text") => Ok("text"),
        Some("code_line") => Ok("code_line"),
        Some("motion") => Ok("motion"),
        Some(_) => Err(invalid()),
    }
}

pub(crate) fn clean_body(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_COMMENT_BODY {
        return Err(invalid());
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn page_limit(raw: Option<i64>) -> Result<i64, ApiError> {
    match raw {
        None => Ok(DEFAULT_ROOT_PAGE),
        Some(limit) if limit < 1 => Err(invalid()),
        Some(limit) => Ok(limit.min(MAX_ROOT_PAGE)),
    }
}

pub(crate) fn comment_scope(
    actor: String,
    prism_id: Uuid,
    key: String,
    payload: &Value,
) -> Result<idempotency::Scope, ApiError> {
    Ok(idempotency::Scope {
        actor,
        action: "prism.comment.create",
        resource: format!("prism:{prism_id}"),
        key,
        request_sha256: idempotency::request_hash(payload)?,
    })
}

pub(crate) async fn require_live_prism(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
) -> Result<(), ApiError> {
    let live: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM prisms WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    if live.is_some() {
        Ok(())
    } else {
        Err(ApiError::new(ErrorCode::NotFound))
    }
}

pub(crate) async fn member_author(
    conn: &mut PgConnection,
    user_id: Uuid,
) -> Result<(String, Option<String>), ApiError> {
    let (display_name, email): (String, String) =
        sqlx::query_as("SELECT display_name, email FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?
            .unwrap_or_else(|| ("Workspace member".to_owned(), String::new()));
    let label = if display_name.trim().is_empty() {
        email.clone()
    } else {
        display_name
    };
    let email = (!email.trim().is_empty()).then_some(email);
    Ok((label, email))
}

pub(crate) async fn load_comment_dto(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    comment_id: Uuid,
) -> Result<Option<PrismCommentDto>, ApiError> {
    let Some(record) = fetch_comment(conn, tenant_id, prism_id, comment_id).await? else {
        return Ok(None);
    };
    let root_id = record.parent_id.unwrap_or(record.id);
    let mut grouped = fetch_placements(conn, tenant_id, prism_id, &[root_id], None).await?;
    let placements = grouped.remove(&root_id).unwrap_or_default();
    Ok(Some(comment_dto(record, placements)))
}

pub(crate) async fn assemble_page(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    roots: Vec<CommentRecord>,
    only_version: Option<i32>,
    invite_email: Option<&str>,
) -> Result<Vec<PrismCommentDto>, ApiError> {
    let root_ids: Vec<Uuid> = roots.iter().map(|record| record.id).collect();
    let replies = fetch_replies(conn, tenant_id, prism_id, &root_ids, only_version).await?;
    let mut placements =
        fetch_placements(conn, tenant_id, prism_id, &root_ids, only_version).await?;
    let (roots, replies) = if let Some(email) = invite_email {
        let mut all = roots.clone();
        all.extend(replies.clone());
        let mut projected = project_invite_records(conn, tenant_id, all, email).await?;
        let projected_replies = projected.split_off(roots.len());
        (projected, projected_replies)
    } else {
        (roots, replies)
    };
    let mut by_root: HashMap<Uuid, Vec<CommentRecord>> = HashMap::new();
    for reply in replies {
        if let Some(parent) = reply.parent_id {
            by_root.entry(parent).or_default().push(reply);
        }
    }
    let mut data = Vec::new();
    for root in roots {
        let root_id = root.id;
        let mut root_placements = placements.remove(&root_id).unwrap_or_default();
        if invite_email.is_some() {
            root_placements = root_placements
                .into_iter()
                .map(sanitize_invite_placement)
                .collect();
        }
        data.push(comment_dto(root, root_placements.clone()));
        if let Some(children) = by_root.remove(&root_id) {
            for child in children {
                data.push(comment_dto(child, root_placements.clone()));
            }
        }
    }
    Ok(data)
}

pub(crate) async fn insert_exact_placement(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    root_id: Uuid,
    version: i32,
    anchor: &Value,
    source: &str,
) -> Result<(), ApiError> {
    let provenance = json!({
        "source": source,
        "actorUserId": Value::Null,
    });
    sqlx::query(
        "INSERT INTO prism_comment_placements \
           (tenant_id, prism_id, root_id, version, anchor_json, mapping_state, \
            placement_revision, provenance_json) \
         VALUES ($1, $2, $3, $4, $5, 'exact', 1, $6)",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(root_id)
    .bind(version)
    .bind(anchor)
    .bind(&provenance)
    .execute(&mut *conn)
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(())
}

pub(crate) fn placement_dto(
    version: i32,
    anchor: Value,
    mapping_state: String,
    placement_revision: i32,
    provenance: Value,
    updated_at: DateTime<Utc>,
) -> PrismCommentPlacementDto {
    PrismCommentPlacementDto {
        version,
        anchor,
        mapping_state,
        placement_revision,
        provenance,
        updated_at: agents_kernel::format_iso_utc(updated_at),
    }
}
