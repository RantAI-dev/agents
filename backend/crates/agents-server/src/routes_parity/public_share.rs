//! Unauthenticated, sandboxed viewer for revoked-safe public Prism share links.
//!
//! The incoming token is hashed with SHA-256 exactly as `agents_prism::generate_public_share_token`
//! does, so only the digest is ever matched against the stored `token_hash`. The resolved body is
//! untrusted content and is rendered inside a script-disabled `iframe srcdoc` under a strict CSP.

use agents_kernel::{ApiError, ErrorCode};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use uuid::Uuid;

use crate::AppState;
use crate::http::request_id;

type LinkRow = (Uuid, String, String, i32, String);

/// No network, no scripts, no external frames; inline styling only, and the viewer cannot be
/// framed by another origin. Applied to the *outer* document, so the srcdoc iframe is also bound.
const CSP: &str =
    "default-src 'none'; style-src 'unsafe-inline'; img-src https: data:; frame-ancestors 'none'";

pub(super) async fn render(state: &AppState, token: &str) -> Response {
    let req_id = request_id::current();
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };

    // generate_public_share_token() hashes the base64url token's raw bytes with SHA-256.
    let digest_hex = agents_mcp::sha256_hex(token);
    let digest = crate::routes_prisms_billing::shared::hex_to_bytes(&digest_hex);

    let row: Option<LinkRow> = match sqlx::query_as(
        "SELECT prism_id, title, kind, version, body_content FROM resolve_prism_public_link($1)",
    )
    .bind(digest.as_slice())
    .fetch_optional(pool.raw_pool())
    .await
    {
        Ok(row) => row,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some((prism_id, title, kind, version, body)) = row else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };

    let safe_title = crate::escape_html(&title);
    let safe_kind = crate::escape_html(&kind);
    let safe_body = crate::escape_html(&body);
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex, nofollow\">\
         <title>{safe_title}</title>\
         <style>body{{margin:0;background:#0b1021;color:#e7ecff;font:15px/1.5 system-ui,sans-serif}}\
         header{{padding:14px 20px;border-bottom:1px solid #26304d;display:flex;\
         align-items:center;justify-content:space-between;gap:16px}}\
         h1{{font-size:18px;margin:0;overflow-wrap:anywhere}}\
         .badge{{font-size:12px;padding:4px 10px;border-radius:999px;background:#1d2947;\
         color:#a9bcf5;white-space:nowrap}}\
         main{{padding:16px}}iframe{{width:100%;min-height:70vh;border:0;background:#fff}}\
         </style></head><body>\
         <header><h1>{safe_title}</h1><span class=\"badge\">{safe_kind} &middot; v{version}</span></header>\
         <main><iframe sandbox=\"\" srcdoc=\"{safe_body}\" title=\"Shared Prism content\" \
         data-prism-id=\"{prism_id}\"></iframe></main></body></html>"
    );

    let mut response = Html(html).into_response();
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(CSP),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    response
}
