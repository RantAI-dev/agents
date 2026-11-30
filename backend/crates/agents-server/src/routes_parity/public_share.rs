//! Unauthenticated, sandboxed viewer for revoked-safe public Prism share links.
//!
//! The incoming token is hashed with SHA-256 exactly as `agents_prism::generate_public_share_token`
//! does, so only the digest is ever matched against the stored `token_hash`. The resolved body is
//! untrusted content rendered inside a zero-egress `sandbox="allow-scripts"` iframe under strict
//! CSP, styled with the version's pinned `design_snapshot_json` and RantAI's warm-minimal chrome.

use agents_kernel::{ApiError, ErrorCode};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use serde_json::Value;
use uuid::Uuid;

use crate::AppState;
use crate::http::request_id;

type LinkRow = (Uuid, String, String, i32, String, Option<Value>);
type InviteRow = (Uuid, String, String, i32, String, Option<Value>, String);

/// Strict zero-egress CSP for public shared Prism viewer: inline scripts/styles for compiled
/// offline React/Mermaid/Deck/HTML inside `sandbox="allow-scripts"` (NO `allow-same-origin`!),
/// zero outbound network (`connect-src 'none'`), and cannot be framed (`frame-ancestors 'none'`).
const CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
    img-src data: blob:; font-src data:; connect-src 'none'; base-uri 'none'; form-action 'none'; \
    object-src 'none'; frame-ancestors 'none'";

fn human_kind_label(kind: &str) -> &'static str {
    match kind {
        "react" | "html" => "Interactive App",
        "deck" => "Slide Deck",
        "mermaid" => "Diagram",
        "svg" => "Visual",
        "markdown" => "Document",
        "code" => "Script",
        _ => "Prism",
    }
}

struct SharedPrism<'a> {
    prism_id: Uuid,
    title: &'a str,
    kind: &'a str,
    version: i32,
    body: &'a str,
    design_snapshot: Option<&'a Value>,
    invited_email: Option<&'a str>,
}

async fn render_shell(state: &AppState, shared: SharedPrism<'_>) -> Response {
    let SharedPrism {
        prism_id,
        title,
        kind,
        version,
        body,
        design_snapshot,
        invited_email,
    } = shared;
    let compiled = crate::routes_prisms_billing::prism_runtime::compile_prism_html(
        state,
        kind,
        title,
        body,
        &format!("pub-{prism_id}-v{version}"),
        design_snapshot,
    )
    .await
    .unwrap_or_else(|_| body.to_owned());

    let safe_title = crate::escape_html(title);
    let safe_kind = human_kind_label(kind);
    let safe_body = crate::escape_html(&compiled);
    let invited_badge = invited_email
        .map(|email| {
            format!(
                "<span class=\"badge\">Invited &middot; {}</span>",
                crate::escape_html(email)
            )
        })
        .unwrap_or_default();
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex, nofollow\">\
         <title>{safe_title}</title>\
         <style>\
         :root{{--bg:#faf9f6;--surface:#ffffff;--ink:#18181b;--muted:#71717a;--hair:#e4e4e7;--pill:#f4f4f5}}\
         @media (prefers-color-scheme:dark){{:root{{--bg:#161614;--surface:#1f1f1c;--ink:#f4f4f2;--muted:#a1a1aa;--hair:#2e2e2a;--pill:#272724}}}}\
         *,*::before,*::after{{box-sizing:border-box}}\
         body{{margin:0;background:var(--bg);color:var(--ink);font:14px/1.5 Inter,system-ui,-apple-system,sans-serif;\
         display:flex;flex-direction:column;min-height:100vh;-webkit-font-smoothing:antialiased}}\
         header{{height:52px;padding:0 20px;border-bottom:1px solid var(--hair);background:var(--surface);\
         display:flex;align-items:center;justify-content:space-between;gap:16px}}\
         .brand{{display:flex;align-items:center;gap:10px;min-width:0}}\
         .dot{{width:8px;height:8px;border-radius:999px;background:#c2613a;flex:none}}\
         h1{{font-size:14.5px;font-weight:600;margin:0;letter-spacing:-0.015em;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}}\
         .meta{{display:flex;align-items:center;gap:8px;flex:none}}\
         .badge{{font-size:12px;font-weight:500;padding:3px 10px;border-radius:999px;background:var(--pill);\
         color:var(--muted);border:1px solid var(--hair);white-space:nowrap}}\
         main{{flex:1;display:flex;padding:16px}}\
         iframe{{flex:1;width:100%;min-height:calc(100vh - 84px);border:1px solid var(--hair);\
         border-radius:14px;background:#ffffff;box-shadow:0 8px 30px rgba(0,0,0,.04)}}\
         @media (max-width:640px){{main{{padding:8px}}iframe{{border-radius:10px}}}}\
         </style></head><body>\
         <header><div class=\"brand\"><span class=\"dot\" aria-hidden=\"true\"></span><h1>{safe_title}</h1></div>\
         <div class=\"meta\">{invited_badge}<span class=\"badge\">{safe_kind} &middot; v{version}</span></div></header>\
         <main><iframe sandbox=\"allow-scripts\" srcdoc=\"{safe_body}\" title=\"Shared Prism content\" \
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
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    response
}

pub(super) async fn render(state: &AppState, token: &str) -> Response {
    let req_id = request_id::current();
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };

    let digest_hex = agents_mcp::sha256_hex(token);
    let digest = crate::routes_prisms_billing::shared::hex_to_bytes(&digest_hex);

    let row: Option<LinkRow> = match sqlx::query_as(
        "SELECT prism_id, title, kind, version, body_content, design_snapshot_json \
         FROM resolve_prism_public_link_v2($1)",
    )
    .bind(digest.as_slice())
    .fetch_optional(pool.raw_pool())
    .await
    {
        Ok(row) => row,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some((prism_id, title, kind, version, body, design_snapshot)) = row else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };

    render_shell(
        state,
        SharedPrism {
            prism_id,
            title: &title,
            kind: &kind,
            version,
            body: &body,
            design_snapshot: design_snapshot.as_ref(),
            invited_email: None,
        },
    )
    .await
}

pub(super) async fn render_invite(state: &AppState, token: &str) -> Response {
    let req_id = request_id::current();
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };

    let digest_hex = agents_mcp::sha256_hex(token);
    let digest = crate::routes_prisms_billing::shared::hex_to_bytes(&digest_hex);

    let row: Option<InviteRow> = match sqlx::query_as(
        "SELECT prism_id, title, kind, version, body_content, design_snapshot_json, invited_email \
         FROM resolve_prism_email_invite($1)",
    )
    .bind(digest.as_slice())
    .fetch_optional(pool.raw_pool())
    .await
    {
        Ok(row) => row,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some((prism_id, title, kind, version, body, design_snapshot, invited_email)) = row else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };

    render_shell(
        state,
        SharedPrism {
            prism_id,
            title: &title,
            kind: &kind,
            version,
            body: &body,
            design_snapshot: design_snapshot.as_ref(),
            invited_email: Some(&invited_email),
        },
    )
    .await
}
