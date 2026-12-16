//! Stored comment rows and placement projections shared by member and invite comment handlers.

use std::collections::HashMap;

use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use super::dto::{PrismCommentDto, PrismCommentPlacementDto};

#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct CommentRecord {
    pub id: Uuid,
    pub prism_id: Uuid,
    pub version: i32,
    pub parent_id: Option<Uuid>,
    pub author_user_id: Option<Uuid>,
    pub author_label: String,
    pub author_email: Option<String>,
    pub anchor_kind: String,
    pub anchor_json: Value,
    pub body: String,
    pub status: String,
    pub resolved_in_version: Option<i32>,
    pub created_at: DateTime<Utc>,
    pub revision: i32,
}

#[derive(Debug, sqlx::FromRow)]
struct PlacementRow {
    root_id: Uuid,
    version: i32,
    anchor_json: Value,
    mapping_state: String,
    placement_revision: i32,
    provenance_json: Value,
    updated_at: DateTime<Utc>,
}

const COMMENT_SELECT: &str = "SELECT c.id, c.prism_id, c.version, c.parent_id, \
    c.author_user_id, c.author_label, c.author_email, c.anchor_kind, c.anchor_json, \
    c.body, c.status, c.resolved_in_version, c.created_at, \
    COALESCE(r.revision, c.revision) AS revision \
    FROM prism_comments c \
    LEFT JOIN prism_comments r \
      ON r.tenant_id = c.tenant_id AND r.id = COALESCE(c.parent_id, c.id)";

pub(crate) async fn fetch_comment(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    comment_id: Uuid,
) -> Result<Option<CommentRecord>, ApiError> {
    let sql = format!("{COMMENT_SELECT} WHERE c.tenant_id = $1 AND c.prism_id = $2 AND c.id = $3");
    sqlx::query_as::<_, CommentRecord>(&sql)
        .bind(tenant_id)
        .bind(prism_id)
        .bind(comment_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))
}

pub(crate) async fn fetch_placements(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    root_ids: &[Uuid],
    only_version: Option<i32>,
) -> Result<HashMap<Uuid, Vec<PrismCommentPlacementDto>>, ApiError> {
    if root_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<PlacementRow> = sqlx::query_as(
        "SELECT root_id, version, anchor_json, mapping_state, placement_revision, \
                provenance_json, updated_at \
         FROM prism_comment_placements \
         WHERE tenant_id = $1 AND prism_id = $2 AND root_id = ANY($3) \
           AND ($4::int IS NULL OR version = $4) \
         ORDER BY root_id ASC, version ASC",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(root_ids.to_vec())
    .bind(only_version)
    .fetch_all(&mut *conn)
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let mut grouped: HashMap<Uuid, Vec<PrismCommentPlacementDto>> = HashMap::new();
    for row in rows {
        grouped
            .entry(row.root_id)
            .or_default()
            .push(PrismCommentPlacementDto {
                version: row.version,
                anchor: row.anchor_json,
                mapping_state: row.mapping_state,
                placement_revision: row.placement_revision,
                provenance: row.provenance_json,
                updated_at: format_iso_utc(row.updated_at),
            });
    }
    Ok(grouped)
}

pub(crate) async fn fetch_roots(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: Option<i32>,
    cursor: Option<Uuid>,
    limit: i64,
) -> Result<Vec<CommentRecord>, ApiError> {
    let sql = format!(
        "{COMMENT_SELECT} \
         WHERE c.tenant_id = $1 AND c.prism_id = $2 AND c.parent_id IS NULL \
           AND ($3::int IS NULL OR c.version = $3) \
           AND ($4::uuid IS NULL OR c.id > $4) \
         ORDER BY c.id ASC LIMIT $5"
    );
    sqlx::query_as::<_, CommentRecord>(&sql)
        .bind(tenant_id)
        .bind(prism_id)
        .bind(version)
        .bind(cursor)
        .bind(limit)
        .fetch_all(&mut *conn)
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))
}

pub(crate) async fn fetch_replies(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    root_ids: &[Uuid],
    version: Option<i32>,
) -> Result<Vec<CommentRecord>, ApiError> {
    if root_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "{COMMENT_SELECT} \
         WHERE c.tenant_id = $1 AND c.prism_id = $2 AND c.parent_id = ANY($3) \
           AND ($4::int IS NULL OR c.version = $4) \
         ORDER BY c.parent_id ASC, c.created_at ASC, c.id ASC"
    );
    sqlx::query_as::<_, CommentRecord>(&sql)
        .bind(tenant_id)
        .bind(prism_id)
        .bind(root_ids.to_vec())
        .bind(version)
        .fetch_all(&mut *conn)
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))
}

pub(crate) fn comment_dto(
    record: CommentRecord,
    placements: Vec<PrismCommentPlacementDto>,
) -> PrismCommentDto {
    PrismCommentDto {
        id: record.id,
        prism_id: record.prism_id,
        version: record.version,
        parent_id: record.parent_id,
        author_user_id: record.author_user_id,
        author_label: record.author_label,
        author_email: record.author_email,
        anchor_kind: record.anchor_kind,
        anchor: record.anchor_json,
        body: record.body,
        status: record.status,
        resolved_in_version: record.resolved_in_version,
        created_at: format_iso_utc(record.created_at),
        revision: record.revision,
        placements,
    }
}

/// Hides workspace author ids and emails from external invitees; their own guest email stays.
pub(crate) fn sanitize_for_invite(mut record: CommentRecord, invite_email: &str) -> CommentRecord {
    let keep_email = record.author_user_id.is_none()
        && record
            .author_email
            .as_deref()
            .is_some_and(|email| email.eq_ignore_ascii_case(invite_email));
    if !keep_email {
        record.author_email = None;
    }
    record.author_user_id = None;
    record
}
