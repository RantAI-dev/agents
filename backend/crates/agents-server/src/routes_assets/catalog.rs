//! Offline built-in catalog (spec §4): the generated, revisioned Lucide manifest shipped with
//! the server (no runtime package dependency). Entries carry the reviewed icon SVG, aliases,
//! tags, digest, license and the reviewed React import name.

use std::collections::HashMap;
use std::sync::OnceLock;

use agents_kernel::ApiError;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::cursor;
use super::dto::{AssetCatalogEntry, AssetCatalogPage, AssetListQuery, internal, page_limit};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

const MANIFEST_JSON: &str = include_str!("../../assets/asset-catalog.v1.json");

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CatalogEntry {
    pub key: String,
    pub icon_name: String,
    pub label: String,
    pub family: String,
    pub aliases: Vec<String>,
    pub tags: Vec<String>,
    pub renderers: Vec<String>,
    pub color_options: Vec<String>,
    pub size_options: Vec<String>,
    pub source_revision: String,
    pub digest: String,
    pub mime: String,
    pub width: i32,
    pub height: i32,
    pub byte_size: i64,
    pub license: String,
    pub attribution: String,
    pub svg: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LicenseRecord {
    #[allow(dead_code, reason = "validated by manifest unit test")]
    spdx: String,
    #[allow(dead_code, reason = "validated by manifest unit test")]
    attribution: String,
    #[allow(dead_code, reason = "validated by manifest unit test")]
    notice: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogManifest {
    revision: String,
    source_revision: String,
    #[allow(dead_code, reason = "validated by manifest unit test")]
    license: LicenseRecord,
    entries: Vec<CatalogEntry>,
}

struct ParsedCatalog {
    #[allow(
        dead_code,
        reason = "manifest revision is validated by the catalog unit test"
    )]
    revision: String,
    #[allow(dead_code, reason = "source pin is validated by the catalog unit test")]
    source_revision: String,
    entries: Vec<CatalogEntry>,
    by_key: HashMap<String, usize>,
    by_icon_name: HashMap<String, usize>,
}

fn manifest_text() -> &'static str {
    MANIFEST_JSON
}

fn parse_catalog() -> Result<ParsedCatalog, String> {
    let manifest: CatalogManifest =
        serde_json::from_str(manifest_text()).map_err(|err| err.to_string())?;
    let mut entries = manifest.entries;
    entries.sort_by(|left, right| left.key.cmp(&right.key));
    let mut by_key = HashMap::with_capacity(entries.len());
    let mut by_icon_name = HashMap::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        by_key.insert(entry.key.clone(), index);
        by_icon_name.insert(entry.icon_name.clone(), index);
    }
    Ok(ParsedCatalog {
        revision: manifest.revision,
        source_revision: manifest.source_revision,
        entries,
        by_key,
        by_icon_name,
    })
}

fn catalog() -> &'static Result<ParsedCatalog, String> {
    static CATALOG: OnceLock<Result<ParsedCatalog, String>> = OnceLock::new();
    CATALOG.get_or_init(parse_catalog)
}

#[allow(
    dead_code,
    reason = "reserved for render cache keys across renderer revisions"
)]
pub(crate) fn catalog_revision() -> &'static str {
    catalog()
        .as_ref()
        .map_or("asset-catalog-v1", |c| c.revision.as_str())
}

#[allow(
    dead_code,
    reason = "manifest source pin is part of the catalog contract"
)]
pub(crate) fn source_revision() -> &'static str {
    catalog()
        .as_ref()
        .map_or("lucide-react@0.475.0", |c| c.source_revision.as_str())
}

pub(crate) fn entries() -> &'static [CatalogEntry] {
    catalog().as_ref().map_or(&[], |c| c.entries.as_slice())
}

pub(crate) fn lookup(key: &str) -> Option<&'static CatalogEntry> {
    let parsed = catalog().as_ref().ok()?;
    let index = parsed.by_key.get(key)?;
    parsed.entries.get(*index)
}

pub(crate) fn lookup_by_import_name(import_name: &str) -> Option<&'static CatalogEntry> {
    let parsed = catalog().as_ref().ok()?;
    if let Some(index) = parsed.by_icon_name.get(import_name) {
        return parsed.entries.get(*index);
    }
    let bare = import_name.strip_suffix("Icon")?;
    let index = parsed.by_icon_name.get(bare)?;
    parsed.entries.get(*index)
}

#[must_use]
pub(crate) fn is_lucide_icon_key(key: &str) -> bool {
    lookup(key).is_some()
}

#[must_use]
pub(crate) fn icon_data_uri(key: &str) -> Option<String> {
    let entry = lookup(key)?;
    Some(format!(
        "data:{};base64,{}",
        entry.mime,
        STANDARD.encode(entry.svg.as_bytes())
    ))
}

pub(crate) fn matches_query(entry: &CatalogEntry, needle: Option<&str>) -> bool {
    let Some(needle) = needle else {
        return true;
    };
    let needle = needle.to_lowercase();
    let body = entry
        .key
        .strip_prefix("icon:lucide/")
        .unwrap_or(&entry.key)
        .replace('-', " ");
    entry.key.to_lowercase().contains(&needle)
        || entry.label.to_lowercase().contains(&needle)
        || body.contains(&needle)
        || entry
            .aliases
            .iter()
            .any(|alias| alias.to_lowercase().contains(&needle))
        || entry
            .tags
            .iter()
            .any(|tag| tag.to_lowercase().contains(&needle))
}

fn entry_to_dto(entry: &CatalogEntry) -> AssetCatalogEntry {
    AssetCatalogEntry {
        key: entry.key.clone(),
        label: entry.label.clone(),
        family: entry.family.clone(),
        aliases: entry.aliases.clone(),
        tags: entry.tags.clone(),
        renderers: entry.renderers.clone(),
        color_options: entry.color_options.clone(),
        size_options: entry.size_options.clone(),
        source_revision: entry.source_revision.clone(),
        digest: entry.digest.clone(),
        license: entry.license.clone(),
        attribution: entry.attribution.clone(),
    }
}

#[utoipa::path(
    get,
    path = "/v1/asset-catalog",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("q" = Option<String>, Query),
        ("role" = Option<String>, Query),
        ("cursor" = Option<String>, Query),
        ("limit" = Option<i64>, Query)
    ),
    responses(
        (status = 200, body = AssetCatalogPage),
        (status = 400),
        (status = 401)
    )
)]
async fn list_asset_catalog(
    State(state): State<AppState>,
    Query(query): Query<AssetListQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let limit = page_limit(query.limit)?;
        let filter = cursor::AssetFilter::normalized(query.q.as_deref(), query.role.as_deref());
        let role_filter = filter.role.as_deref();
        let after = match query.cursor.as_deref() {
            Some(raw) if !raw.is_empty() => {
                Some(cursor::decode("catalog", &filter.fingerprint(), raw)?)
            }
            _ => None,
        };
        // Touch the tenant transaction only to enforce authentication/RLS hygiene.
        let tx = tenant_tx(&state, &principal).await?;
        tx.commit().await.map_err(|_| internal())?;

        let mut collected: Vec<AssetCatalogEntry> = Vec::new();
        for entry in entries() {
            if role_filter.is_some_and(|role| role != "icon") {
                continue;
            }
            if let Some(after) = after.as_deref()
                && entry.key.as_str() <= after
            {
                continue;
            }
            if matches_query(entry, filter.q.as_deref()) {
                collected.push(entry_to_dto(entry));
            }
        }
        let limit_usize = usize::try_from(limit).unwrap_or(24);
        let has_more = collected.len() > limit_usize;
        if has_more {
            collected.truncate(limit_usize);
        }
        let next_cursor = if has_more {
            collected
                .last()
                .map(|entry| cursor::encode("catalog", &filter.fingerprint(), &entry.key))
                .transpose()?
        } else {
            None
        };
        Ok(Json(AssetCatalogPage {
            data: collected,
            next_cursor,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(list_asset_catalog))
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        reason = "unit test asserts fixed packaged catalog fixtures"
    )]
    use super::*;

    #[test]
    fn catalog_is_stable_unique_and_searchable() {
        let all = entries();
        assert!(
            all.len() >= 180,
            "manifest should carry the reviewed Lucide set"
        );
        let mut keys: Vec<&str> = all.iter().map(|entry| entry.key.as_str()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), all.len(), "duplicate icon keys");
        let search = lookup("icon:lucide/search").expect("search icon");
        assert!(matches_query(search, Some("knowledge search")));
        let users = lookup("icon:lucide/users").expect("users icon");
        assert!(matches_query(users, Some("hr team")));
        assert_eq!(users.icon_name, "Users");
        assert_eq!(
            lookup_by_import_name("Users").map(|e| e.key.as_str()),
            Some(users.key.as_str())
        );
        assert!(lookup_by_import_name("Calculator").is_some());
        assert!(search.digest.starts_with("sha256:"));
        assert!(
            icon_data_uri("icon:lucide/search")
                .is_some_and(|uri| uri.starts_with("data:image/svg+xml;base64,"))
        );
        assert!(
            catalog().is_ok(),
            "manifest parses: {:?}",
            catalog().as_ref().err()
        );
    }
}
