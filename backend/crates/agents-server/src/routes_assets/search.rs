//! Bounded `search_assets` tool for one server-bound chat turn (spec §4, §7).
//!
//! The model chooses only `query`, `role`, `scope` and `cursor`. Tenant, actor, chat, project
//! and run come from the server turn, and every page assigns (or reuses) turn-local handles.

use agents_auth::sessions::ActorRef;
use agents_kernel::{ApiError, ErrorCode};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::catalog::{self, CatalogEntry};
use super::cursor;
use super::dto::{self, internal};
use super::turn::{self, safe_caption};
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx_for_actor;
use crate::routes_workspace::kb_tool_output::ToolExecOutput;
use crate::routes_workspace::project_access::evaluate_project_access;

pub(crate) const SEARCH_ASSETS_TOOL: &str = "search_assets";
const PAGE_SIZE: usize = 12;
const MAX_QUERY_CHARS: usize = 200;
const MAX_RESULTS: i64 = 200;

#[must_use]
pub(crate) fn is_asset_tool(name: &str) -> bool {
    name == SEARCH_ASSETS_TOOL
}

#[must_use]
pub(crate) fn search_asset_tool_definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": SEARCH_ASSETS_TOOL,
            "description": "Search the assets available to this conversation and the built-in Lucide icon catalog. Returns bounded pages of at most 12 items, assigning turn-local asset handles you can place in HTML or React artifacts.",
            "parameters": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search words such as hr team, IT support or logo" },
                    "role": {
                        "type": "string",
                        "enum": dto::ASSET_ROLES,
                        "description": "Optional asset role filter"
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["all", "chat", "project", "catalog"],
                        "description": "Optional server-scoped search area; defaults to all"
                    },
                    "cursor": { "type": "string", "description": "Opaque cursor from the previous page" }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        }
    })
}

fn fail(summary: &str, error: &str, message: &str) -> ToolExecOutput {
    ToolExecOutput {
        ok: false,
        summary: summary.to_owned(),
        payload: json!({ "error": error, "message": message }),
        new_citations: Vec::new(),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SearchItem {
    handle: String,
    label: String,
    role: String,
    origin: String,
    width: Option<i32>,
    height: Option<i32>,
    #[serde(rename = "use")]
    allowed_use: String,
    caption: String,
}

#[derive(Debug, Clone)]
struct ParsedArgs {
    query: String,
    role: Option<String>,
    scope: String,
    cursor: Option<String>,
}

fn parse_args(args: &Value) -> Result<ParsedArgs, ToolExecOutput> {
    let Some(object) = args.as_object() else {
        return Err(fail(
            "Invalid search_assets arguments",
            "invalid_arguments",
            "Arguments must be a JSON object.",
        ));
    };
    for key in object.keys() {
        if !matches!(key.as_str(), "query" | "role" | "scope" | "cursor") {
            return Err(fail(
                "Invalid search_assets arguments",
                "unknown_argument",
                "Only query, role, scope and cursor are accepted.",
            ));
        }
    }
    let query = object
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.chars().count() <= MAX_QUERY_CHARS)
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            fail(
                "Invalid search_assets query",
                "invalid_arguments",
                "query is required and bounded to 200 characters.",
            )
        })?;
    let role = match object.get("role") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            dto::validate_role(trimmed).map_err(|_| {
                fail(
                    "Invalid search_assets role",
                    "invalid_arguments",
                    "role must be a supported asset role.",
                )
            })?;
            Some(trimmed.to_owned())
        }
        Some(_) => {
            return Err(fail(
                "Invalid search_assets role",
                "invalid_arguments",
                "role must be a string.",
            ));
        }
    };
    let scope = match object.get("scope") {
        None | Some(Value::Null) => "all".to_owned(),
        Some(Value::String(value))
            if matches!(value.as_str(), "all" | "chat" | "project" | "catalog") =>
        {
            value.clone()
        }
        Some(_) => {
            return Err(fail(
                "Invalid search_assets scope",
                "invalid_arguments",
                "scope must be all, chat, project or catalog.",
            ));
        }
    };
    let cursor_value = match object.get("cursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) if !value.trim().is_empty() => Some(value.clone()),
        Some(_) => {
            return Err(fail(
                "Invalid search_assets cursor",
                "invalid_arguments",
                "cursor must be an opaque string from a previous page.",
            ));
        }
    };
    Ok(ParsedArgs {
        query,
        role,
        scope,
        cursor: cursor_value,
    })
}

fn escape_like(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

#[derive(Debug, Clone)]
struct AssetCandidate {
    group: u8,
    asset_id: Uuid,
    label: String,
    role: String,
    origin: String,
    width: Option<i32>,
    height: Option<i32>,
    allowed_use: String,
    #[allow(
        dead_code,
        reason = "carried for future caption parity; label is the safe caption"
    )]
    source_sha256: String,
}

#[derive(Debug, Clone)]
enum Candidate {
    Asset(AssetCandidate),
    Builtin(&'static CatalogEntry),
}

impl Candidate {
    fn cursor_key(&self) -> String {
        match self {
            Self::Asset(asset) => {
                let prefix = if asset.group == 0 { "chat" } else { "project" };
                format!("{prefix}:{}", asset.asset_id)
            }
            Self::Builtin(entry) => format!("catalog:{}", entry.key),
        }
    }
}

fn after_cursor(candidate: &Candidate, cursor: Option<&str>) -> bool {
    let Some(cursor) = cursor else {
        return true;
    };
    match candidate {
        Candidate::Asset(asset) => {
            if let Some(raw) = cursor.strip_prefix("chat:")
                && let Ok(id) = Uuid::parse_str(raw)
            {
                return match asset.group {
                    0 => asset.asset_id < id,
                    _ => true,
                };
            }
            if let Some(raw) = cursor.strip_prefix("project:")
                && let Ok(id) = Uuid::parse_str(raw)
            {
                return match asset.group {
                    0 => false,
                    1 => asset.asset_id < id,
                    _ => true,
                };
            }
            if cursor.starts_with("catalog:") {
                return false;
            }
            false
        }
        Candidate::Builtin(entry) => {
            if let Some(raw) = cursor.strip_prefix("catalog:") {
                return entry.key.as_str() > raw;
            }
            // after chat/project pages the catalog comes next
            cursor.starts_with("chat:") || cursor.starts_with("project:")
        }
    }
}

type AssetRow = (
    Uuid,
    String,
    String,
    String,
    Option<i32>,
    Option<i32>,
    String,
    String,
);

fn parse_asset_row(row: AssetRow, group: u8) -> AssetCandidate {
    let (asset_id, label, role, origin, width, height, allowed_use, source_sha256) = row;
    AssetCandidate {
        group,
        asset_id,
        label,
        role,
        origin,
        width,
        height,
        allowed_use,
        source_sha256,
    }
}

fn item_from_candidate(candidate: &Candidate, handle: String, allowed_use: String) -> SearchItem {
    match candidate {
        Candidate::Asset(asset) => {
            let caption = safe_caption(&asset.label);
            SearchItem {
                handle,
                label: caption.clone(),
                role: asset.role.clone(),
                origin: asset.origin.clone(),
                width: asset.width,
                height: asset.height,
                allowed_use,
                caption,
            }
        }
        Candidate::Builtin(entry) => {
            let caption = safe_caption(&entry.label);
            SearchItem {
                handle,
                label: caption.clone(),
                role: "icon".to_owned(),
                origin: "built_in".to_owned(),
                width: Some(entry.width),
                height: Some(entry.height),
                allowed_use,
                caption,
            }
        }
    }
}

/// Executes `search_assets` for the server-bound chat turn.
pub(crate) async fn execute_search_assets_tool(
    state: &AppState,
    actor: &ActorRef,
    session_id: Option<Uuid>,
    run_id: Uuid,
    args: &Value,
) -> ToolExecOutput {
    let parsed = match parse_args(args) {
        Ok(parsed) => parsed,
        Err(output) => return output,
    };
    let Some(chat_id) = session_id else {
        return fail(
            "No conversation",
            "no_chat",
            "Asset search needs a saved conversation turn.",
        );
    };
    let principal = agents_auth::sessions::Principal::background(*actor);
    let result: Result<ToolExecOutput, ApiError> = async {
        let mut tx = tenant_tx_for_actor(state, actor).await?;
        let tenant = actor.tenant_id.as_uuid();
        let user = actor.user_id.as_uuid();
        let chat_row: Option<(Option<Uuid>,)> = sqlx::query_as(
            "SELECT project_id FROM chat_sessions \
             WHERE tenant_id = $1 AND id = $2 AND user_id = $3 AND deleted_at IS NULL \
               AND NOT is_incognito AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(tenant)
        .bind(chat_id)
        .bind(user)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((project_id,)) = chat_row else {
            return Ok(fail(
                "Conversation not found",
                "not_found",
                "This conversation is not available.",
            ));
        };
        let run_live: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM chat_runs \
             WHERE tenant_id = $1 AND session_id = $2 AND id = $3 AND user_id = $4)",
        )
        .bind(tenant)
        .bind(chat_id)
        .bind(run_id)
        .bind(user)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        if !run_live {
            return Ok(fail(
                "Conversation turn not found",
                "not_found",
                "This assistant turn is not available.",
            ));
        }

        let scope_key = format!("asset-search:{tenant}:{user}:{chat_id}:{run_id}");
        let filter = format!(
            "q={};role={};scope={};project={}",
            parsed.query.to_lowercase(),
            parsed.role.as_deref().unwrap_or(""),
            parsed.scope,
            project_id.map(|id| id.to_string()).unwrap_or_default()
        );
        let cursor_key = match parsed.cursor.as_deref() {
            Some(raw) => Some(cursor::decode(&scope_key, &filter, raw)?),
            None => None,
        };
        let pattern = format!("%{}%", escape_like(&parsed.query));
        let mut candidates: Vec<Candidate> = Vec::new();
        let mut seen_asset_ids: Vec<Uuid> = Vec::new();

        if parsed.scope == "all" || parsed.scope == "chat" {
            let rows: Vec<AssetRow> = sqlx::query_as(
                "SELECT a.id, a.label, a.role, a.origin_kind, r.width, r.height, \
                        COALESCE(ta.allowed_use, b.allowed_use) AS allowed_use, a.source_sha256 \
                 FROM assets a \
                 JOIN asset_renditions r ON r.tenant_id = a.tenant_id AND r.asset_id = a.id \
                   AND r.variant = 'canonical' AND r.revoked_at IS NULL \
                 LEFT JOIN turn_assets ta ON ta.tenant_id = a.tenant_id AND ta.asset_id = a.id \
                   AND ta.chat_id = $2 AND ta.run_id = $3 AND ta.actor_user_id = $4 \
                 LEFT JOIN LATERAL ( \
                   SELECT b.allowed_use FROM asset_bindings b \
                   JOIN chat_sessions s ON s.tenant_id = b.tenant_id AND s.id = b.chat_id \
                   WHERE b.tenant_id = a.tenant_id AND b.asset_id = a.id \
                     AND b.scope_kind = 'chat_message' AND b.chat_id = $2 \
                     AND b.revoked_at IS NULL AND s.deleted_at IS NULL AND NOT s.is_incognito \
                     AND (s.expires_at IS NULL OR s.expires_at > now()) \
                   ORDER BY b.created_at DESC, b.id DESC LIMIT 1 \
                 ) b ON true \
                 WHERE a.tenant_id = $1 AND a.revoked_at IS NULL AND a.status = 'ready' \
                   AND (ta.id IS NOT NULL OR b.allowed_use IS NOT NULL) \
                   AND ($5::text IS NULL OR a.role = $5) \
                   AND (a.label ILIKE $6 ESCAPE '\\' OR a.role ILIKE $6 ESCAPE '\\') \
                 ORDER BY a.id DESC LIMIT $7",
            )
            .bind(tenant)
            .bind(chat_id)
            .bind(run_id)
            .bind(user)
            .bind(parsed.role.as_deref())
            .bind(&pattern)
            .bind(MAX_RESULTS)
            .fetch_all(tx.conn())
            .await
            .map_err(|_| internal())?;
            for row in rows {
                let candidate = parse_asset_row(row, 0);
                seen_asset_ids.push(candidate.asset_id);
                candidates.push(Candidate::Asset(candidate));
            }
        }

        if (parsed.scope == "all" || parsed.scope == "project")
            && let Some(project_id) = project_id
            && evaluate_project_access(&mut tx, actor.user_id, project_id)
                .await?
                .is_some_and(|access| access.can_view)
        {
            let rows: Vec<AssetRow> = sqlx::query_as(
                "SELECT a.id, a.label, a.role, a.origin_kind, r.width, r.height, \
                        b.allowed_use AS allowed_use, a.source_sha256 \
                 FROM assets a \
                 JOIN asset_renditions r ON r.tenant_id = a.tenant_id AND r.asset_id = a.id \
                   AND r.variant = 'canonical' AND r.revoked_at IS NULL \
                 JOIN LATERAL ( \
                   SELECT b.allowed_use FROM asset_bindings b \
                   WHERE b.tenant_id = a.tenant_id AND b.asset_id = a.id \
                     AND b.scope_kind = 'project' AND b.project_id = $2 \
                     AND b.revoked_at IS NULL \
                   ORDER BY b.created_at DESC, b.id DESC LIMIT 1 \
                 ) b ON true \
                 WHERE a.tenant_id = $1 AND a.revoked_at IS NULL AND a.status = 'ready' \
                   AND ($3::text IS NULL OR a.role = $3) \
                   AND (a.label ILIKE $4 ESCAPE '\\' OR a.role ILIKE $4 ESCAPE '\\') \
                 ORDER BY a.id DESC LIMIT $5",
            )
            .bind(tenant)
            .bind(project_id)
            .bind(parsed.role.as_deref())
            .bind(&pattern)
            .bind(MAX_RESULTS)
            .fetch_all(tx.conn())
            .await
            .map_err(|_| internal())?;
            for row in rows {
                let candidate = parse_asset_row(row, 1);
                if seen_asset_ids.contains(&candidate.asset_id) {
                    continue;
                }
                seen_asset_ids.push(candidate.asset_id);
                candidates.push(Candidate::Asset(candidate));
            }
        }

        if (parsed.scope == "all" || parsed.scope == "catalog")
            && parsed.role.as_deref().is_none_or(|role| role == "icon")
        {
            for entry in catalog::entries() {
                if catalog::matches_query(entry, Some(&parsed.query)) {
                    candidates.push(Candidate::Builtin(entry));
                }
            }
        }

        let mut after = candidates
            .iter()
            .filter(|candidate| after_cursor(candidate, cursor_key.as_deref()));
        let mut page: Vec<&Candidate> = Vec::with_capacity(PAGE_SIZE + 1);
        for candidate in after.by_ref() {
            page.push(candidate);
            if page.len() > PAGE_SIZE {
                break;
            }
        }
        let has_more = page.len() > PAGE_SIZE;
        if has_more {
            page.truncate(PAGE_SIZE);
        }
        let next_cursor = if has_more {
            page.last()
                .map(|candidate| cursor::encode(&scope_key, &filter, &candidate.cursor_key()))
                .transpose()?
        } else {
            None
        };

        let mut items: Vec<SearchItem> = Vec::with_capacity(page.len());
        for candidate in page {
            match candidate {
                Candidate::Asset(asset) => {
                    let audience = if asset.origin == "project" {
                        "project"
                    } else {
                        "chat"
                    };
                    let (handle, allowed_use) = turn::handle_for_search_asset(
                        &mut tx,
                        &principal,
                        chat_id,
                        run_id,
                        asset.asset_id,
                        &asset.allowed_use,
                        audience,
                    )
                    .await?;
                    items.push(item_from_candidate(candidate, handle, allowed_use));
                }
                Candidate::Builtin(entry) => {
                    items.push(item_from_candidate(
                        candidate,
                        entry.key.clone(),
                        "place".to_owned(),
                    ));
                }
            }
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(ToolExecOutput {
            ok: true,
            summary: format!("Found {} available asset(s)", items.len()),
            payload: json!({
                "assets": items,
                "nextCursor": next_cursor,
            }),
            new_citations: Vec::new(),
        })
    }
    .await;
    match result {
        Ok(output) => output,
        Err(err) if err.code == ErrorCode::InvalidRequest => fail(
            "Invalid search_assets cursor",
            "invalid_cursor",
            "The cursor is not valid for this turn and filter.",
        ),
        Err(_) => fail(
            "Asset search unavailable",
            "unavailable",
            "Asset search is temporarily unavailable.",
        ),
    }
}
