//! Offline built-in catalog (spec §4): the Lucide icon keys shipped in the sandbox pin, served
//! as data with no runtime package dependency.

use agents_kernel::ApiError;
use agents_storage::sha256_hex;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::cursor;
use super::dto::{AssetCatalogEntry, AssetCatalogPage, AssetListQuery, internal, page_limit};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

/// Lucide 0.475.0 icon names, stored as lower-kebab keys.
const LUCIDE_KEYS: &[&str] = &[
    "activity",
    "airplay",
    "alarm-clock",
    "alert-circle",
    "alert-octagon",
    "alert-triangle",
    "align-center",
    "align-justify",
    "align-left",
    "align-right",
    "anchor",
    "aperture",
    "archive",
    "arrow-down",
    "arrow-left",
    "arrow-right",
    "arrow-up",
    "at-sign",
    "award",
    "bar-chart",
    "bar-chart-2",
    "bar-chart-3",
    "battery",
    "bell",
    "bell-ring",
    "book",
    "book-open",
    "bookmark",
    "box",
    "briefcase",
    "calendar",
    "calendar-check",
    "calendar-clock",
    "camera",
    "check",
    "check-circle",
    "check-square",
    "chevron-down",
    "chevron-left",
    "chevron-right",
    "chevron-up",
    "chevrons-left",
    "chevrons-right",
    "circle",
    "clapperboard",
    "clipboard",
    "clipboard-check",
    "clipboard-list",
    "clock",
    "cloud",
    "cloud-download",
    "cloud-upload",
    "code",
    "code-2",
    "coffee",
    "columns",
    "command",
    "compass",
    "copy",
    "cpu",
    "credit-card",
    "crop",
    "database",
    "download",
    "edit",
    "edit-2",
    "edit-3",
    "eye",
    "eye-off",
    "file",
    "file-code",
    "file-image",
    "file-text",
    "film",
    "filter",
    "flag",
    "folder",
    "folder-open",
    "frame",
    "gauge",
    "gift",
    "git-branch",
    "globe",
    "grid",
    "hand",
    "hash",
    "headphones",
    "headset",
    "heart",
    "help-circle",
    "history",
    "home",
    "image",
    "inbox",
    "info",
    "key",
    "layers",
    "layout",
    "layout-dashboard",
    "layout-grid",
    "layout-list",
    "life-buoy",
    "link",
    "list",
    "lock",
    "log-in",
    "log-out",
    "mail",
    "map",
    "map-pin",
    "maximize",
    "menu",
    "message-circle",
    "message-square",
    "mic",
    "minus",
    "monitor",
    "moon",
    "more-horizontal",
    "more-vertical",
    "move",
    "music",
    "navigation",
    "package",
    "paperclip",
    "pause",
    "pen-tool",
    "percent",
    "phone",
    "pie-chart",
    "play",
    "plus",
    "power",
    "printer",
    "refresh-cw",
    "repeat",
    "rotate-cw",
    "rss",
    "save",
    "search",
    "send",
    "server",
    "settings",
    "share",
    "share-2",
    "shield",
    "shield-check",
    "shopping-bag",
    "shopping-cart",
    "sidebar",
    "sliders",
    "smartphone",
    "sparkles",
    "speaker",
    "square",
    "star",
    "sun",
    "table",
    "tablet",
    "tag",
    "target",
    "terminal",
    "thumbs-down",
    "thumbs-up",
    "trash",
    "trending-up",
    "triangle",
    "truck",
    "type",
    "umbrella",
    "unlock",
    "upload",
    "user",
    "user-check",
    "user-minus",
    "user-plus",
    "users",
    "video",
    "volume",
    "wallet",
    "wifi",
    "wrench",
    "x",
    "zap",
    "zoom-in",
    "zoom-out",
];

const SOURCE_REVISION: &str = "lucide-react@0.475.0";

fn label_from_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for (index, word) in key.split('-').enumerate() {
        if index > 0 {
            out.push(' ');
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

fn semantic_aliases(key: &str) -> &'static [&'static str] {
    match key {
        "search" => &["find", "lookup", "knowledge search"],
        "users" => &["team", "people", "hr team"],
        "user" => &["person", "profile", "employee"],
        "headset" => &["support", "it support", "help desk"],
        "headphones" => &["audio", "support"],
        "monitor" => &["dashboard", "display", "screen"],
        "layout-dashboard" => &["dashboard", "overview", "HR dashboard"],
        "database" => &["data", "storage", "IT"],
        "server" => &["infrastructure", "IT"],
        "shield" => &["security", "IT support", "protection"],
        "shield-check" => &["security", "verified", "IT support"],
        "wrench" => &["tool", "IT support", "settings"],
        "settings" => &["configure", "preferences", "gear"],
        "life-buoy" => &["help", "IT support"],
        "file-text" => &["document", "policy"],
        "image" => &["picture", "photo", "asset"],
        "clapperboard" => &["video", "film", "motion"],
        "sparkles" => &["magic", "generate", "illustration"],
        _ => &[],
    }
}

fn semantic_tags(key: &str) -> Vec<String> {
    let mut tags = Vec::new();
    if key == "users" {
        tags.push("hr".to_owned());
        tags.push("team".to_owned());
    }
    if key == "headset" || key == "life-buoy" || key == "wrench" {
        tags.push("it".to_owned());
        tags.push("support".to_owned());
    }
    if key == "search" {
        tags.push("knowledge".to_owned());
    }
    tags
}

fn catalog_entry(key: &str) -> AssetCatalogEntry {
    let icon_key = format!("icon:lucide/{key}");
    let digest_source = format!("{icon_key}@{SOURCE_REVISION}");
    let mut aliases = vec![key.to_owned()];
    for alias in semantic_aliases(key) {
        if !aliases.iter().any(|existing| existing == alias) {
            aliases.push((*alias).to_owned());
        }
    }
    let mut tags = semantic_tags(key);
    for part in key.split('-') {
        if !tags.iter().any(|existing| existing == part) {
            tags.push(part.to_owned());
        }
    }
    AssetCatalogEntry {
        key: icon_key,
        label: label_from_key(key),
        family: "lucide".to_owned(),
        aliases,
        tags,
        renderers: vec![
            "html".to_owned(),
            "react".to_owned(),
            "markdown".to_owned(),
            "deck".to_owned(),
            "motion".to_owned(),
            "svg".to_owned(),
        ],
        color_options: vec![
            "currentColor".to_owned(),
            "brand".to_owned(),
            "custom".to_owned(),
        ],
        size_options: vec![
            "16".to_owned(),
            "20".to_owned(),
            "24".to_owned(),
            "32".to_owned(),
            "48".to_owned(),
        ],
        source_revision: SOURCE_REVISION.to_owned(),
        digest: format!("sha256:{}", sha256_hex(digest_source.as_bytes())),
        license: "ISC".to_owned(),
        attribution: "Lucide Contributors".to_owned(),
    }
}

fn matches_query(entry: &AssetCatalogEntry, q: Option<&str>) -> bool {
    let Some(needle) = q else {
        return true;
    };
    let needle = needle.to_lowercase();
    let key_body = entry
        .key
        .strip_prefix("icon:lucide/")
        .unwrap_or(&entry.key)
        .replace('-', " ");
    entry.key.to_lowercase().contains(&needle)
        || entry.label.to_lowercase().contains(&needle)
        || key_body.contains(&needle)
        || entry
            .aliases
            .iter()
            .any(|alias| alias.to_lowercase().contains(&needle))
        || entry
            .tags
            .iter()
            .any(|tag| tag.to_lowercase().contains(&needle))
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

        let mut keys: Vec<&str> = LUCIDE_KEYS.to_vec();
        keys.sort_unstable();
        let mut collected: Vec<AssetCatalogEntry> = Vec::new();
        for key in keys {
            if role_filter.is_some_and(|role| role != "icon") {
                continue;
            }
            let entry = catalog_entry(key);
            if let Some(after) = after.as_deref()
                && entry.key.as_str() <= after
            {
                continue;
            }
            if matches_query(&entry, filter.q.as_deref()) {
                collected.push(entry);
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
        let entries: Vec<AssetCatalogEntry> =
            LUCIDE_KEYS.iter().map(|key| catalog_entry(key)).collect();
        let mut keys: Vec<&str> = entries.iter().map(|entry| entry.key.as_str()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), entries.len(), "duplicate icon keys");
        let search = entries
            .iter()
            .find(|entry| entry.key == "icon:lucide/search")
            .expect("search icon");
        assert!(matches_query(search, Some("knowledge search")));
        let users = entries
            .iter()
            .find(|entry| entry.key == "icon:lucide/users")
            .expect("users icon");
        assert!(matches_query(users, Some("hr team")));
        assert!(search.digest.starts_with("sha256:"));
    }
}
