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

/// Safe display label for a workspace member shown to an external invitee.
fn member_label(display_name: Option<&str>) -> String {
    let name = display_name.unwrap_or_default().trim();
    if name.is_empty() || name.contains('@') {
        "Workspace member".to_owned()
    } else {
        name.chars().take(120).collect()
    }
}

/// Dedicated invite projection: guest aliases instead of addresses, public-safe member labels,
/// no internal author ids and no later-version identifiers. Applied to roots, replies and replay.
pub(crate) struct InviteProjection {
    member_labels: HashMap<Uuid, String>,
    guest_aliases: HashMap<String, String>,
    next_guest: usize,
}

impl InviteProjection {
    pub(crate) async fn load(
        conn: &mut PgConnection,
        tenant_id: Uuid,
        records: &[CommentRecord],
        invite_email: &str,
    ) -> Result<Self, ApiError> {
        let mut user_ids: Vec<Uuid> = records
            .iter()
            .filter_map(|record| record.author_user_id)
            .collect();
        user_ids.sort_unstable();
        user_ids.dedup();
        let mut member_labels = HashMap::new();
        if !user_ids.is_empty() {
            let rows: Vec<(Uuid, String)> =
                sqlx::query_as("SELECT id, display_name FROM users WHERE id = ANY($1)")
                    .bind(&user_ids)
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            for (id, display_name) in rows {
                member_labels.insert(id, member_label(Some(&display_name)));
            }
        }
        let mut guest_aliases = HashMap::new();
        let mut next_guest = 0_usize;
        for record in records {
            if record.author_user_id.is_some() {
                continue;
            }
            let key = record
                .author_email
                .as_deref()
                .map(str::to_ascii_lowercase)
                .filter(|email| !email.is_empty())
                .unwrap_or_else(|| {
                    if !invite_email.is_empty() {
                        invite_email.to_ascii_lowercase()
                    } else {
                        "guest".to_owned()
                    }
                });
            guest_aliases.entry(key).or_insert_with(|| {
                next_guest += 1;
                format!("Guest {next_guest}")
            });
        }
        let _ = tenant_id;
        Ok(Self {
            member_labels,
            guest_aliases,
            next_guest,
        })
    }

    pub(crate) fn project(
        &mut self,
        mut record: CommentRecord,
        invite_email: &str,
    ) -> CommentRecord {
        if let Some(user_id) = record.author_user_id {
            record.author_label = self
                .member_labels
                .get(&user_id)
                .cloned()
                .unwrap_or_else(|| "Workspace member".to_owned());
        } else {
            let key = record
                .author_email
                .as_deref()
                .map(str::to_ascii_lowercase)
                .filter(|email| !email.is_empty())
                .unwrap_or_else(|| {
                    if !invite_email.is_empty() {
                        invite_email.to_ascii_lowercase()
                    } else {
                        "guest".to_owned()
                    }
                });
            let alias = self.guest_aliases.get(&key).cloned().unwrap_or_else(|| {
                self.next_guest += 1;
                let alias = format!("Guest {}", self.next_guest);
                self.guest_aliases.insert(key, alias.clone());
                alias
            });
            record.author_label = alias;
        }
        record.author_user_id = None;
        record.author_email = None;
        record.resolved_in_version = None;
        record
    }
}

/// Projects one freshly created invite comment for the response returned to that guest.
pub(crate) async fn project_invite_records(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    records: Vec<CommentRecord>,
    invite_email: &str,
) -> Result<Vec<CommentRecord>, ApiError> {
    let mut projection = InviteProjection::load(conn, tenant_id, &records, invite_email).await?;
    Ok(records
        .into_iter()
        .map(|record| projection.project(record, invite_email))
        .collect())
}

/// Removes internal actor/version history from a placement shown through an invite.
pub(crate) fn sanitize_invite_placement(
    mut placement: PrismCommentPlacementDto,
) -> PrismCommentPlacementDto {
    let source = placement
        .provenance
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("original")
        .to_owned();
    placement.provenance = serde_json::json!({ "source": source });
    placement
}
