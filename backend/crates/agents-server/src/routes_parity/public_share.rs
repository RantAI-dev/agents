//! Unauthenticated, sandboxed viewer for revoked-safe public Prism share links.
//!
//! The incoming token is hashed with SHA-256 exactly as `agents_prism::generate_public_share_token`
//! does, so only the digest is ever matched against the stored `token_hash`. The resolved body is
//! untrusted content rendered inside a zero-egress `sandbox="allow-scripts"` iframe under strict
//! CSP, styled with the version's pinned `design_snapshot_json` and RantAI's warm-minimal chrome.

use agents_kernel::{ApiError, ErrorCode, TenantId};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use serde_json::Value;
use uuid::Uuid;

use crate::AppState;
use crate::http::request_id;

type LinkRow = (Uuid, Uuid, String, String, i32, String, Option<Value>);
type InviteRow = (
    Uuid,
    Uuid,
    String,
    String,
    i32,
    String,
    Option<Value>,
    String,
);

/// Strict zero-egress CSP for public shared Prism viewer: inline scripts/styles for compiled
/// offline React/Mermaid/Deck/HTML inside `sandbox="allow-scripts"` (NO `allow-same-origin`!),
/// zero outbound network (`connect-src 'none'`), and cannot be framed (`frame-ancestors 'none'`).
const CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
    img-src data: blob:; font-src data:; connect-src 'none'; base-uri 'none'; form-action 'none'; \
    object-src 'none'; frame-ancestors 'none'";

/// Outer shell CSP for personal email-invite viewer (`/s/invite/{token}`): allows same-origin
/// `/s/invite/{token}/comments` fetch while the untrusted Prism iframe stays strictly zero-egress.
const INVITE_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
    img-src data: blob:; font-src data:; connect-src 'self'; base-uri 'none'; form-action 'none'; \
    object-src 'none'; frame-ancestors 'none'";

fn human_kind_label(kind: &str) -> &'static str {
    match kind {
        "react" | "html" => "Interactive App",
        "deck" => "Slide Deck",
        "motion" => "Motion",
        "mermaid" => "Diagram",
        "svg" => "Visual",
        "markdown" => "Document",
        "code" => "Script",
        _ => "Prism",
    }
}

struct SharedPrism<'a> {
    tenant_id: Uuid,
    prism_id: Uuid,
    title: &'a str,
    kind: &'a str,
    version: i32,
    body: &'a str,
    design_snapshot: Option<&'a Value>,
    invited_email: Option<&'a str>,
    invite_token: Option<&'a str>,
}

fn invite_comments_panel(token: &str) -> String {
    let safe_tok = crate::escape_html(token);
    format!(
        r#"<aside id="cpanel" class="cpanel" hidden>
  <div class="cpanel__head"><strong>Comments</strong><button type="button" id="cclose" class="cbtn">&times;</button></div>
  <div id="clist" class="cpanel__list"></div>
  <form id="cform" class="cpanel__form">
    <div id="canchor" class="canchor" hidden></div>
    <textarea id="cbody" rows="2" placeholder="Leave feedback on this Prism..." required></textarea>
    <div class="cpanel__acts">
      <button type="button" id="cpick" class="cbtn">Pin element</button>
      <button type="submit" class="cbtn cbtn--pri">Comment</button>
    </div>
  </form>
</aside>
<script>
(function(){{
  var tok = "{safe_tok}";
  var url = "/s/invite/" + encodeURIComponent(tok) + "/comments";
  var panel = document.getElementById("cpanel");
  var toggle = document.getElementById("ctoggle");
  var closeBtn = document.getElementById("cclose");
  var list = document.getElementById("clist");
  var form = document.getElementById("cform");
  var bodyEl = document.getElementById("cbody");
  var pickBtn = document.getElementById("cpick");
  var anchorEl = document.getElementById("canchor");
  var iframe = document.querySelector("iframe");
  var picking = false, pendingAnchor = null;
  function esc(s){{ return String(s||"").replace(/[&<>"]/g,function(c){{return ({{"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;"}})[c];}}); }}
  function setPick(on){{
    picking = on;
    pickBtn.classList.toggle("cbtn--pri", on);
    pickBtn.textContent = on ? "Click preview..." : "Pin element";
    try{{ iframe.contentWindow.postMessage({{source:"rantai-prism-host",type:"comment-mode",enabled:on}},"*"); }}catch(_){{}}
  }}
  window.addEventListener("message",function(ev){{
    if(!iframe || ev.source !== iframe.contentWindow) return;
    var d = ev.data;
    if(!d || d.source !== "rantai-prism" || d.type !== "pick") return;
    pendingAnchor = {{ kind:"element", anchor:{{ xPct:d.xPct, yPct:d.yPct, selector:d.selector, tagName:d.tagName, quotedText:d.quotedText, openTag:d.openTag, nth:d.nth, of:d.of }} }};
    anchorEl.hidden = false;
    anchorEl.textContent = "Pinned: " + (d.quotedText || d.selector || d.tagName || "element");
    setPick(false);
    panel.hidden = false;
    bodyEl.focus();
  }});
  function render(items){{
    toggle.textContent = "Comments (" + items.filter(function(i){{return i.status==="open";}}).length + ")";
    if(!items.length){{ list.innerHTML = '<p class="cempty">No comments yet. Click "Pin element" or write below.</p>'; return; }}
    list.innerHTML = items.map(function(c){{
      var tag = c.anchor && (c.anchor.quotedText || c.anchor.selector) ? '<div class="ctag">'+esc((c.anchor.quotedText||c.anchor.selector).slice(0,70))+'</div>' : '';
      return '<div class="citem"><div class="cmeta"><span>'+esc(c.authorLabel)+'</span><span>v'+c.version+(c.status==="resolved"?" · Resolved":"")+'</span></div>'+tag+'<div class="ctext">'+esc(c.body)+'</div></div>';
    }}).join("");
  }}
  function load(){{ fetch(url).then(function(r){{return r.ok?r.json():null;}}).then(function(d){{if(d&&d.data)render(d.data);}}); }}
  toggle.addEventListener("click",function(){{ panel.hidden = !panel.hidden; if(!panel.hidden) load(); }});
  closeBtn.addEventListener("click",function(){{ panel.hidden = true; setPick(false); }});
  pickBtn.addEventListener("click",function(){{ setPick(!picking); }});
  form.addEventListener("submit",function(ev){{
    ev.preventDefault();
    var text = bodyEl.value.trim(); if(!text) return;
    fetch(url,{{ method:"POST", headers:{{"Content-Type":"application/json"}}, body:JSON.stringify({{ body:text, anchorKind: pendingAnchor?pendingAnchor.kind:"general", anchor: pendingAnchor?pendingAnchor.anchor:{{}} }}) }})
      .then(function(r){{ if(r.ok){{ bodyEl.value=""; pendingAnchor=null; anchorEl.hidden=true; load(); }} }});
  }});
  load();
}})();
</script>"#
    )
}

async fn render_shell(state: &AppState, shared: SharedPrism<'_>) -> Response {
    let SharedPrism {
        tenant_id,
        prism_id,
        title,
        kind,
        version,
        body,
        design_snapshot,
        invited_email,
        invite_token,
    } = shared;
    let Some(db) = &state.db else {
        return ApiError::new(ErrorCode::NotFound).into_response(&request_id::current());
    };
    // The share token authorizes this exact version, not the source upload. Resolve only the
    // version's immutable pins for the token's tenant; a revoked pin fails closed with the same
    // 404 as an authenticated preview and never leaks a raw handle.
    let pins = match crate::routes_assets::render::load_pins_for_tenant(
        db,
        TenantId::from_uuid(tenant_id),
        prism_id,
        version,
    )
    .await
    {
        Ok(pins) => pins,
        Err(err) => return err.into_response(&request_id::current()),
    };
    let prepared =
        match crate::routes_assets::render::resolve_for_render(&state.storage, &pins, kind, body)
            .await
        {
            Ok(prepared) => prepared,
            Err(err) => return err.into_response(&request_id::current()),
        };
    let compiled = match crate::routes_prisms_billing::prism_runtime::compile_prism_html(
        state,
        kind,
        title,
        &prepared.source,
        &format!("pub-{tenant_id}-{prism_id}-v{version}"),
        design_snapshot,
        &prepared.media,
    )
    .await
    {
        Ok(preview) => preview.html,
        Err(err) => return err.into_response(&request_id::current()),
    };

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
    let comment_toggle = invite_token
        .map(|_| "<button type=\"button\" id=\"ctoggle\" class=\"cbtn\">Comments</button>")
        .unwrap_or_default();
    let comment_drawer = invite_token.map(invite_comments_panel).unwrap_or_default();
    // A document is HTML we wrote ourselves with only safe links in it, so they may open a tab.
    // Every other kind runs its author's code and gets no way out.
    let frame_sandbox = if kind == "markdown" {
        "allow-scripts allow-popups allow-popups-to-escape-sandbox"
    } else {
        "allow-scripts"
    };
    let csp_header = if invite_token.is_some() {
        INVITE_CSP
    } else {
        CSP
    };
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex, nofollow\">\
         <title>{safe_title}</title>\
         <style>\
         :root{{--bg:#faf9f6;--surface:#ffffff;--ink:#18181b;--muted:#71717a;--hair:#e4e4e7;--pill:#f4f4f5;--acc:#c2613a}}\
         @media (prefers-color-scheme:dark){{:root{{--bg:#161614;--surface:#1f1f1c;--ink:#f4f4f2;--muted:#a1a1aa;--hair:#2e2e2a;--pill:#272724}}}}\
         *,*::before,*::after{{box-sizing:border-box}}\
         body{{margin:0;background:var(--bg);color:var(--ink);font:14px/1.5 Inter,system-ui,-apple-system,sans-serif;\
         display:flex;flex-direction:column;min-height:100vh;-webkit-font-smoothing:antialiased}}\
         header{{height:52px;padding:0 20px;border-bottom:1px solid var(--hair);background:var(--surface);\
         display:flex;align-items:center;justify-content:space-between;gap:16px}}\
         .brand{{display:flex;align-items:center;gap:10px;min-width:0}}\
         .dot{{width:8px;height:8px;border-radius:999px;background:var(--acc);flex:none}}\
         h1{{font-size:14.5px;font-weight:600;margin:0;letter-spacing:-0.015em;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}}\
         .meta{{display:flex;align-items:center;gap:8px;flex:none}}\
         .badge{{font-size:12px;font-weight:500;padding:3px 10px;border-radius:999px;background:var(--pill);\
         color:var(--muted);border:1px solid var(--hair);white-space:nowrap}}\
         .cbtn{{height:28px;padding:0 10px;border-radius:8px;border:1px solid var(--hair);background:var(--surface);\
         color:var(--ink);font-size:12px;font-weight:500;cursor:pointer}}\
         .cbtn--pri{{background:var(--acc);border-color:var(--acc);color:#fff}}\
         main{{flex:1;display:flex;padding:16px;gap:14px}}\
         iframe{{flex:1;width:100%;min-height:calc(100vh - 84px);border:1px solid var(--hair);\
         border-radius:14px;background:#ffffff;box-shadow:0 8px 30px rgba(0,0,0,.04)}}\
         .cpanel{{width:320px;flex:none;display:flex;flex-direction:column;border:1px solid var(--hair);\
         border-radius:14px;background:var(--surface);overflow:hidden;max-height:calc(100vh - 84px)}}\
         .cpanel[hidden]{{display:none}}\
         .cpanel__head{{display:flex;align-items:center;justify-content:space-between;padding:12px 14px;border-bottom:1px solid var(--hair)}}\
         .cpanel__list{{flex:1;overflow-y:auto;padding:12px;display:flex;flex-direction:column;gap:8px}}\
         .cempty{{color:var(--muted);font-size:12.5px;margin:8px 0}}\
         .citem{{padding:9px 10px;border-radius:10px;border:1px solid var(--hair);background:var(--bg)}}\
         .cmeta{{display:flex;justify-content:space-between;font-size:11.5px;color:var(--muted);margin-bottom:4px}}\
         .ctag{{font-size:11px;color:var(--acc);margin-bottom:4px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}}\
         .ctext{{font-size:13px;white-space:pre-wrap}}\
         .cpanel__form{{padding:10px 12px;border-top:1px solid var(--hair);display:flex;flex-direction:column;gap:8px}}\
         .canchor{{font-size:11px;color:var(--acc);padding:4px 8px;border-radius:6px;background:var(--pill)}}\
         .cpanel__form textarea{{width:100%;resize:vertical;border:1px solid var(--hair);border-radius:8px;padding:8px;\
         background:var(--bg);color:var(--ink);font:inherit;font-size:13px}}\
         .cpanel__acts{{display:flex;justify-content:space-between;gap:8px}}\
         @media (max-width:640px){{main{{padding:8px;flex-direction:column}}iframe{{border-radius:10px}}.cpanel{{width:100%}}}}\
         </style></head><body>\
         <header><div class=\"brand\"><span class=\"dot\" aria-hidden=\"true\"></span><h1>{safe_title}</h1></div>\
         <div class=\"meta\">{invited_badge}{comment_toggle}<span class=\"badge\">{safe_kind} &middot; v{version}</span></div></header>\
         <main><iframe sandbox=\"{frame_sandbox}\" srcdoc=\"{safe_body}\" title=\"Shared Prism content\" \
         data-prism-id=\"{prism_id}\"></iframe>{comment_drawer}</main></body></html>"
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
        HeaderValue::from_static(csp_header),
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
        "SELECT tenant_id, prism_id, title, kind, version, body_content, design_snapshot_json \
         FROM resolve_prism_public_link_v2($1)",
    )
    .bind(digest.as_slice())
    .fetch_optional(pool.raw_pool())
    .await
    {
        Ok(row) => row,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some((tenant_id, prism_id, title, kind, version, body, design_snapshot)) = row else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };
    // Existing Motion links stay revoked until public delivery has a pinned-proof resolver.
    if kind == "motion" {
        return StatusCode::NOT_FOUND.into_response();
    }

    render_shell(
        state,
        SharedPrism {
            tenant_id,
            prism_id,
            title: &title,
            kind: &kind,
            version,
            body: &body,
            design_snapshot: design_snapshot.as_ref(),
            invited_email: None,
            invite_token: None,
        },
    )
    .await
}

/// A Motion invite opens the web app's review page: the film needs the WebAssembly engine, which
/// this shell's zero-egress, inline-only CSP cannot run. The token travels in the fragment, so it
/// never reaches a server log or a `Referer` again; the caller has already checked its shape.
fn motion_review_redirect(token: &str) -> Response {
    let location = format!("/review#{token}");
    let Ok(value) = HeaderValue::from_str(&location) else {
        return ApiError::new(ErrorCode::NotFound).into_response(&request_id::current());
    };
    let mut response = StatusCode::SEE_OTHER.into_response();
    let headers = response.headers_mut();
    headers.insert(header::LOCATION, value);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    response
}

pub(super) async fn render_invite(state: &AppState, token: &str) -> Response {
    let req_id = request_id::current();
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };

    let digest_hex = agents_mcp::sha256_hex(token);
    let digest = crate::routes_prisms_billing::shared::hex_to_bytes(&digest_hex);

    let row: Option<InviteRow> = match sqlx::query_as(
        "SELECT tenant_id, prism_id, title, kind, version, body_content, design_snapshot_json, \
                invited_email \
         FROM resolve_prism_email_invite($1)",
    )
    .bind(digest.as_slice())
    .fetch_optional(pool.raw_pool())
    .await
    {
        Ok(row) => row,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some((tenant_id, prism_id, title, kind, version, body, design_snapshot, invited_email)) =
        row
    else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };
    if kind == "motion" {
        return motion_review_redirect(token);
    }

    render_shell(
        state,
        SharedPrism {
            tenant_id,
            prism_id,
            title: &title,
            kind: &kind,
            version,
            body: &body,
            design_snapshot: design_snapshot.as_ref(),
            invited_email: Some(&invited_email),
            invite_token: Some(token),
        },
    )
    .await
}
