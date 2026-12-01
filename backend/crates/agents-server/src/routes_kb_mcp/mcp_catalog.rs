//! Built-in open MCP catalog: curated one-click entries and the admin enable/disable floor.
//!
//! Every entry is a public, vendor-hosted MCP endpoint. Connecting one creates an ordinary
//! `mcp_servers` row tagged with `catalog_id`, so the rest of the system (credentials, grants,
//! sync, invocation approvals) works unchanged. A second "Connect" click reuses that row instead
//! of creating a duplicate, which is what makes the UI button idempotent.

use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode, UserId};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::McpServerDto;
use super::mcp_grants::evaluate_mcp_access;
use super::mcp_oauth_discovery::catalog_client_id;
use super::mcp_policy::{endpoint_allowed_by_policy, is_tenant_admin, load_mcp_policy};
use super::mcp_servers::{server_dto_by_id, sync_server_tools_by_id};
use super::mcp_skills::default_skill_md;
use super::workspace_features::{WorkspaceFeature, require_member_feature};
use super::{grant_creator, invalid, not_found};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

#[derive(Debug, Clone, Copy)]
pub(super) struct CatalogEntry {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub endpoint_url: &'static str,
    pub auth_mode: &'static str,
    pub auth_hint: &'static str,
    pub glyph: &'static str,
    pub default_credential_mode: &'static str,
    /// How this provider can authenticate. `oauth_dcr` = RFC 7591 dynamic registration, so
    /// one-click sign-in works with no operator configuration. `oauth_app` = a pre-registered
    /// OAuth app (`MCP_OAUTH_<ID>_CLIENT_ID`/`_CLIENT_SECRET`) is required. `bearer_token` = a PAT
    /// is always available as the manual fallback. `none` = public server.
    pub auth_capabilities: &'static [&'static str],
}

const CATALOG: &[CatalogEntry] = &[
    CatalogEntry {
        id: "github",
        name: "GitHub",
        description: "Issues, pull requests, repositories, and code search",
        endpoint_url: "https://api.githubcopilot.com/mcp/",
        auth_mode: "oauth2",
        auth_hint: "Sign in with GitHub or paste a fine-grained Personal Access Token.",
        glyph: "workflow",
        default_credential_mode: "personal",
        auth_capabilities: &["oauth_app", "bearer_token"],
    },
    CatalogEntry {
        id: "linear",
        name: "Linear",
        description: "Issues, cycles, projects, and team triage",
        endpoint_url: "https://mcp.linear.app/mcp",
        auth_mode: "oauth2",
        auth_hint: "One-click OAuth sign-in with Linear.",
        glyph: "auto",
        default_credential_mode: "personal",
        auth_capabilities: &["oauth_dcr"],
    },
    CatalogEntry {
        id: "notion",
        name: "Notion",
        description: "Workspace pages, databases, and comments",
        endpoint_url: "https://mcp.notion.com/mcp",
        auth_mode: "oauth2",
        auth_hint: "One-click OAuth sign-in with Notion.",
        glyph: "browser",
        default_credential_mode: "personal",
        auth_capabilities: &["oauth_dcr"],
    },
    CatalogEntry {
        id: "sentry",
        name: "Sentry",
        description: "Error triage, stack traces, and release diagnostics",
        endpoint_url: "https://mcp.sentry.dev/mcp",
        auth_mode: "oauth2",
        auth_hint: "Sign in with Sentry or paste an auth token.",
        glyph: "shield",
        default_credential_mode: "personal",
        auth_capabilities: &["oauth_dcr"],
    },
    CatalogEntry {
        id: "stripe",
        name: "Stripe",
        description: "Customers, invoices, subscriptions, and payments",
        endpoint_url: "https://mcp.stripe.com",
        auth_mode: "oauth2",
        auth_hint: "Sign in with Stripe or paste a restricted API key.",
        glyph: "slides",
        default_credential_mode: "personal",
        auth_capabilities: &["oauth_dcr"],
    },
    CatalogEntry {
        id: "figma",
        name: "Figma",
        description: "Design files, components, and layout inspection",
        endpoint_url: "https://mcp.figma.com/mcp",
        auth_mode: "oauth2",
        auth_hint: "One-click OAuth sign-in with Figma.",
        glyph: "design",
        default_credential_mode: "personal",
        auth_capabilities: &["oauth_app", "bearer_token"],
    },
    CatalogEntry {
        id: "atlassian",
        name: "Atlassian",
        description: "Jira issues and Confluence pages",
        endpoint_url: "https://mcp.atlassian.com/v1/mcp",
        auth_mode: "oauth2",
        auth_hint: "One-click OAuth sign-in with Atlassian.",
        glyph: "compass",
        default_credential_mode: "personal",
        auth_capabilities: &["oauth_dcr"],
    },
    CatalogEntry {
        id: "cloudflare",
        name: "Cloudflare Docs",
        description: "Cloudflare developer docs and reference lookup",
        endpoint_url: "https://docs.mcp.cloudflare.com/mcp",
        auth_mode: "none",
        auth_hint: "Public open MCP server — no login required.",
        glyph: "globe",
        default_credential_mode: "tenant_service",
        auth_capabilities: &["none"],
    },
];

pub(super) fn catalog_entry(id: &str) -> Option<&'static CatalogEntry> {
    CATALOG.iter().find(|entry| entry.id == id)
}

/// Catalog matching compares endpoints with trailing slashes removed, because vendors publish
/// `.../mcp` and `.../mcp/` interchangeably.
///
/// ONLY scheme and host are case-folded: a path is case-sensitive per RFC 3986, so lowercasing it
/// would make `https://host/MCP` match `https://host/mcp` and attach the wrong server.
fn normalized_endpoint(url: &str) -> String {
    let trimmed = url.trim();
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return trimmed.trim_end_matches('/').to_owned();
    };
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let port = parsed
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    format!(
        "{}://{host}{port}{}",
        parsed.scheme().to_ascii_lowercase(),
        parsed.path().trim_end_matches('/')
    )
}

/// Lowercased `scheme://authority`, used as a cheap SQL pre-filter for endpoint matching.
fn endpoint_authority(url: &str) -> Option<String> {
    let uri = url.trim().parse::<axum::http::Uri>().ok()?;
    Some(format!(
        "{}://{}",
        uri.scheme_str()?.to_ascii_lowercase(),
        uri.authority()?.as_str().to_ascii_lowercase()
    ))
}

/// One-click OAuth needs either RFC 7591 registration or a pre-registered client id in the
/// environment; everything else is a manual token, and the UI must say so instead of failing.
fn supports_one_click_oauth(entry: &CatalogEntry) -> bool {
    entry.auth_capabilities.contains(&"oauth_dcr") || catalog_client_id(Some(entry.id)).is_some()
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpCatalogItemDto {
    pub id: String,
    pub name: String,
    pub description: String,
    pub endpoint_url: String,
    pub auth_mode: String,
    pub auth_hint: String,
    pub glyph: String,
    pub enabled_by_admin: bool,
    #[serde(default)]
    pub connected_server_id: Option<Uuid>,
    /// `not_connected`, `connected`, `needs_auth`, `needs_reauth`, or `disabled`.
    pub connection_status: String,
    pub tool_count: i64,
    /// Provider authentication capabilities, e.g. `["oauth_dcr"]` or `["oauth_app","bearer_token"]`.
    #[serde(default)]
    pub auth_capabilities: Vec<String>,
    #[serde(default)]
    pub supports_one_click_oauth: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpCatalogResponse {
    pub data: Vec<McpCatalogItemDto>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct CatalogServerRow {
    id: Uuid,
    catalog_id: Option<String>,
    endpoint_url: String,
    is_enabled: bool,
    is_global: bool,
}

fn connection_status(
    row: &CatalogServerRow,
    auth_mode: &str,
    connection: Option<&(String, String, Option<DateTime<Utc>>)>,
) -> String {
    if !row.is_enabled {
        return "disabled".to_owned();
    }
    match connection {
        Some((_, status, expires_at)) => {
            let expired = expires_at.is_some_and(|expires| expires <= Utc::now());
            match status.as_str() {
                _ if expired => "needs_reauth".to_owned(),
                "connected" => "connected".to_owned(),
                "needs_reauth" => "needs_reauth".to_owned(),
                "error" => "needs_auth".to_owned(),
                _ => "needs_auth".to_owned(),
            }
        }
        // A public server needs no credential row to be usable.
        None if auth_mode == "none" => "connected".to_owned(),
        None => "needs_auth".to_owned(),
    }
}

#[utoipa::path(
    get, path = "/v1/mcp/catalog", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses((status = 200, body = McpCatalogResponse), (status = 401))
)]
async fn list_mcp_catalog(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let policy = load_mcp_policy(&mut tx).await?;
        let visible = super::mcp_grants::visible_mcp_server_ids(&mut tx, principal.user_id).await?;
        let servers: Vec<CatalogServerRow> = sqlx::query_as(
            "SELECT id, catalog_id, endpoint_url, is_enabled, is_global FROM mcp_servers \
             WHERE id = ANY($1) ORDER BY id ASC",
        )
        .bind(&visible)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let counts: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT server_id, count(*) FROM mcp_tools WHERE server_id = ANY($1) \
             GROUP BY server_id",
        )
        .bind(&visible)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        // The RLS policy on `mcp_connections` already limits this to the caller's own rows plus
        // the tenant service row, so no extra filter is needed here.
        let connections: Vec<(Uuid, String, String, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT server_id, auth_kind, status, oauth_expires_at FROM mcp_connections \
             WHERE server_id = ANY($1)",
        )
        .bind(&visible)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        let data = CATALOG
            .iter()
            .map(|entry| {
                let target = normalized_endpoint(entry.endpoint_url);
                let server = servers.iter().find(|row| {
                    row.catalog_id.as_deref() == Some(entry.id)
                        || normalized_endpoint(&row.endpoint_url) == target
                });
                let connection = server.and_then(|row| {
                    connections
                        .iter()
                        .find(|(server_id, _, _, _)| *server_id == row.id)
                        .map(|(_, auth_kind, status, expires_at)| {
                            (auth_kind.clone(), status.clone(), *expires_at)
                        })
                });
                McpCatalogItemDto {
                    id: entry.id.to_owned(),
                    name: entry.name.to_owned(),
                    description: entry.description.to_owned(),
                    endpoint_url: entry.endpoint_url.to_owned(),
                    auth_mode: entry.auth_mode.to_owned(),
                    auth_hint: entry.auth_hint.to_owned(),
                    glyph: entry.glyph.to_owned(),
                    enabled_by_admin: !policy
                        .disabled_catalog_ids
                        .iter()
                        .any(|disabled| disabled == entry.id)
                        && endpoint_allowed_by_policy(entry.endpoint_url, &policy.allowed_origins),
                    connected_server_id: server.map(|row| row.id),
                    connection_status: server.map_or_else(
                        || "not_connected".to_owned(),
                        |row| connection_status(row, entry.auth_mode, connection.as_ref()),
                    ),
                    tool_count: server
                        .and_then(|row| {
                            counts
                                .iter()
                                .find(|(server_id, _)| *server_id == row.id)
                                .map(|(_, count)| *count)
                        })
                        .unwrap_or(0),
                    auth_capabilities: entry
                        .auth_capabilities
                        .iter()
                        .map(|capability| (*capability).to_owned())
                        .collect(),
                    supports_one_click_oauth: supports_one_click_oauth(entry),
                }
            })
            .collect::<Vec<_>>();
        Ok(Json(McpCatalogResponse { data }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// The visible server already connected for this catalog entry, if the caller can see one, plus
/// whether the caller may re-enable it.
async fn existing_catalog_server(
    tx: &mut TenantTx<'_>,
    user: UserId,
    entry: &CatalogEntry,
) -> Result<Option<(Uuid, bool, bool, bool)>, ApiError> {
    let target = normalized_endpoint(entry.endpoint_url);
    let authority = endpoint_authority(entry.endpoint_url);
    let rows: Vec<CatalogServerRow> = sqlx::query_as(
        "SELECT id, catalog_id, endpoint_url, is_enabled, is_global FROM mcp_servers \
         WHERE catalog_id = $1 OR ($2::text IS NOT NULL AND lower(split_part(endpoint_url, '/', 3)) = $2) \
         ORDER BY (catalog_id = $1) DESC, id ASC",
    )
    .bind(entry.id)
    .bind(authority.as_deref().and_then(|value| value.split_once("://").map(|(_, rest)| rest)))
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    for row in rows {
        if row.catalog_id.as_deref() != Some(entry.id)
            && normalized_endpoint(&row.endpoint_url) != target
        {
            continue;
        }
        if let Some(access) = evaluate_mcp_access(tx, user, row.id).await?
            && access.can_view
        {
            return Ok(Some((
                row.id,
                row.is_enabled,
                access.can_edit,
                row.is_global,
            )));
        }
    }
    Ok(None)
}

#[utoipa::path(
    post, path = "/v1/mcp/catalog/{catalog_id}/connect", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("catalog_id" = String, Path)),
    responses((status = 200, body = McpServerDto), (status = 400), (status = 401), (status = 403), (status = 404))
)]
async fn connect_mcp_catalog(
    State(state): State<AppState>,
    Path(catalog_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let entry = catalog_entry(catalog_id.trim()).ok_or_else(not_found)?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let policy = load_mcp_policy(&mut tx).await?;
        if policy
            .disabled_catalog_ids
            .iter()
            .any(|disabled| disabled == entry.id)
        {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        if !endpoint_allowed_by_policy(entry.endpoint_url, &policy.allowed_origins) {
            return Err(invalid());
        }
        require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Tools).await?;
        let is_admin = is_tenant_admin(&mut tx, principal.user_id).await?;
        let credential_mode = if entry.auth_mode == "none" || policy.allow_personal_servers {
            entry.default_credential_mode
        } else if is_admin {
            "tenant_service"
        } else {
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        };
        // Built-in catalog apps are workspace integrations: the row is visible to every member and
        // its configuration is tenant-admin-only, while each member supplies their own credential.
        let skill_md = default_skill_md(entry.id);

        let existing = existing_catalog_server(&mut tx, principal.user_id, entry).await?;
        let (server_id, created) = match existing {
            Some((id, enabled, can_edit, is_global)) => {
                // Re-enabling a workspace integration is global configuration. A member's Connect
                // click may reuse and sign in to it, but never flip the workspace switch back on.
                let may_enable = can_edit && (is_admin || !is_global);
                sqlx::query(
                    "UPDATE mcp_servers SET \
                       is_enabled = CASE WHEN $2 THEN true ELSE is_enabled END, \
                       is_global = true, \
                       skill_md = CASE WHEN skill_md = '' THEN $3 ELSE skill_md END \
                     WHERE id = $1",
                )
                .bind(id)
                .bind(may_enable && !enabled)
                .bind(skill_md)
                .execute(tx.conn())
                .await
                .map_err(|_| internal())?;
                (id, false)
            }
            None => {
                let id = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO mcp_servers \
                       (id, tenant_id, name, endpoint_url, credential_mode, owner_user_id, catalog_id, \
                        skill_md, is_global) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, true)",
                )
                .bind(id)
                .bind(principal.tenant_id.as_uuid())
                .bind(entry.name)
                .bind(entry.endpoint_url)
                .bind(credential_mode)
                .bind(principal.user_id.as_uuid())
                .bind(entry.id)
                .bind(skill_md)
                .execute(tx.conn())
                .await
                .map_err(super::write_error)?;
                grant_creator(&mut tx, principal.user_id, "mcp_server", id).await?;
                (id, true)
            }
        };
        let dto = server_dto_by_id(&mut tx, principal.user_id, server_id).await?;
        tx.commit().await.map_err(|_| internal())?;

        // Public open MCP servers have no credential to enter, so fetch their tools right away.
        // Best effort: a slow or offline vendor must not fail the connect call.
        let dto = if entry.auth_mode == "none" && (created || dto.tools.is_empty()) {
            sync_server_tools_by_id(&state, &principal, server_id)
                .await
                .unwrap_or(dto)
        } else {
            dto
        };
        Ok((StatusCode::OK, Json(dto)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_mcp_catalog))
        .routes(routes!(connect_mcp_catalog))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_ids_are_unique_and_well_formed() {
        let mut seen = Vec::new();
        for entry in CATALOG {
            assert!(
                entry
                    .id
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch == '-')
            );
            assert!(
                !seen.contains(&entry.id),
                "duplicate catalog id {}",
                entry.id
            );
            seen.push(entry.id);
        }
    }

    #[test]
    fn endpoints_normalize_trailing_slash_and_case() {
        assert_eq!(
            normalized_endpoint("https://api.githubcopilot.com/mcp/"),
            normalized_endpoint("https://API.githubcopilot.com/mcp")
        );
    }

    #[test]
    fn unknown_catalog_id_is_not_found() {
        assert!(catalog_entry("nope").is_none());
        assert!(catalog_entry("linear").is_some());
    }
}
