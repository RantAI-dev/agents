//! Isolated offline preview compilation (`GET /v1/prisms/{id}/versions/{version}/render`) and
//! hardened Docker sandbox execution (`POST /v1/prisms/{id}/run`).
//!
//! All Docker/S3 operations execute strictly OUTSIDE Postgres `TenantTx`. Compiled HTML is
//! served with strict zero-egress CSP (`connect-src 'none'; base-uri 'none'; form-action 'none';
//! object-src 'none'`) and cached by content SHA-256.

use agents_db::rbac::{AccessLevel, AuthzRequest};
use agents_kernel::{ApiError, ErrorCode};
use agents_mcp::jcs::sha256_hex;
use agents_prism::svg_diagnostics;
use std::collections::HashMap;

use agents_sandbox::{
    CodeLanguage, DeckDocument, ResolvedDesignPalette, SandboxSessionScope,
    render_deck_html_with_palette_and_media, render_markdown_article_with_resolved,
    resolve_svg_theme, wrap_html_preview_with_palette,
};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{Html, IntoResponse, Response};
use serde_json::Value;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::dto::{PrismRunOutputDto, RunPrismCodeRequest, RunPrismCodeResponse, SkippedOutputDto};
use super::shared::{authenticate, authorize, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::internal;

const MAX_BUNDLE_CACHE_ENTRIES: usize = 64;
/// A run can leave thousands of files behind; the answer names this many of the skipped ones.
const MAX_REPORTED_SKIPS: usize = 50;

const RENDER_CACHE_REVISION: &str = "v7";

/// Strict zero-egress CSP for isolated interactive Prism previews (`sandbox allow-scripts`
/// WITHOUT `allow-same-origin`). Forces an opaque origin even on direct browser navigation to
/// `/render`, and blocks all network fetches, forms, objects, and base-URI tricks.
pub(crate) const ISOLATED_PREVIEW_CSP: &str = "default-src 'none'; sandbox allow-scripts; \
    script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; \
    connect-src 'none'; base-uri 'none'; form-action 'none'; object-src 'none'";

fn cache_get(state: &AppState, key: &str) -> Option<String> {
    state
        .prism_bundle_cache
        .lock()
        .ok()
        .and_then(|map| map.get(key).cloned())
}

fn cache_put(state: &AppState, key: String, html: String) {
    if let Ok(mut map) = state.prism_bundle_cache.lock() {
        if map.len() >= MAX_BUNDLE_CACHE_ENTRIES
            && let Some(evict) = map.keys().next().cloned()
        {
            map.remove(&evict);
        }
        map.insert(key, html);
    }
}

/// A compiled preview plus whether its build succeeded, so the render endpoint can say so
/// machine-readably instead of leaving the caller to sniff the HTML.
pub(crate) struct CompiledPreview {
    pub html: String,
    pub build_ok: bool,
}

/// Compiles any Prism kind (`react`, `mermaid`, `html`, `svg`, `deck`, `markdown`, `code`) into a
/// self-contained zero-network HTML document suitable for `<iframe sandbox="allow-scripts">`.
/// Build errors are returned as diagnostic HTML with `postMessage` error telemetry and are NEVER
/// cached.
#[allow(
    clippy::too_many_arguments,
    reason = "render inputs are the persisted kind, title, resolved source and media"
)]
pub(crate) async fn compile_prism_html(
    state: &AppState,
    kind: &str,
    title: &str,
    body: &str,
    content_sha256: &str,
    design_snapshot: Option<&Value>,
    media: &HashMap<String, String>,
) -> Result<CompiledPreview, ApiError> {
    let palette = ResolvedDesignPalette::from_snapshot(design_snapshot);
    let design_hash = design_snapshot
        .and_then(|v| serde_json::to_string(v).ok())
        .map_or_else(|| "default".to_owned(), |s| sha256_hex(&s));
    let cache_key = format!(
        "{RENDER_CACHE_REVISION}:{kind}:{content_sha256}:{}:{}:{design_hash}",
        sha256_hex(title),
        sha256_hex(body),
    );
    if let Some(cached) = cache_get(state, &cache_key) {
        return Ok(CompiledPreview {
            html: cached,
            build_ok: true,
        });
    }

    let (html, cacheable, build_ok) = match kind {
        "react" => match state
            .sandbox
            .build_react_preview_with_palette(body, title, &palette)
            .await
        {
            Ok(built) => (built.html, true, true),
            Err(err) => {
                let escaped = crate::escape_html(&err.to_string());
                let doc = wrap_html_preview_with_palette(
                    &format!(
                        "<div style=\"margin:24px;padding:18px 20px;border-radius:12px;\
                         border:1px solid #fecaca;background:#fef2f2;color:#991b1b;\
                         font:13px/1.55 ui-monospace,monospace;white-space:pre-wrap\">\
                         <strong>React build failed</strong>\n\n{escaped}</div>\
                         <script>try{{window.parent.postMessage({{source:'rantai-prism',type:'error',\
                         message:{}}},'*')}}catch(_){{}}</script>",
                        serde_json::to_string(&err.to_string())
                            .unwrap_or_else(|_| "\"React build failed\"".to_owned())
                    ),
                    title,
                    &palette,
                );
                (doc, false, false)
            }
        },
        "mermaid" => match state
            .sandbox
            .build_mermaid_preview_with_palette(body, title, &palette)
            .await
        {
            Ok(built) => (built.html, true, true),
            Err(err) => {
                let escaped = crate::escape_html(&err.to_string());
                let doc = wrap_html_preview_with_palette(
                    &format!(
                        "<div style=\"margin:24px;padding:18px 20px;border-radius:12px;\
                         border:1px solid #fecaca;background:#fef2f2;color:#991b1b;\
                         font:13px/1.55 ui-monospace,monospace;white-space:pre-wrap\">\
                         <strong>Mermaid build failed</strong>\n\n{escaped}</div>\
                         <script>try{{window.parent.postMessage({{source:'rantai-prism',type:'error',\
                         message:{}}},'*')}}catch(_){{}}</script>",
                        serde_json::to_string(&err.to_string())
                            .unwrap_or_else(|_| "\"Mermaid build failed\"".to_owned())
                    ),
                    title,
                    &palette,
                );
                (doc, false, false)
            }
        },
        "html" => {
            let build_ok = !body.trim().is_empty();
            (
                wrap_html_preview_with_palette(body, title, &palette),
                build_ok,
                build_ok,
            )
        }
        "svg" => {
            let build_ok = svg_diagnostics(body).is_empty();
            // The theme travels inside the SVG itself, so it still resolves when the file
            // is taken out of this page (exported, shared, or shown as an image).
            let themed = resolve_svg_theme(body, &palette);
            (
                wrap_html_preview_with_palette(
                    &format!(
                        "<div style=\"min-height:100vh;display:flex;align-items:center;\
                         justify-content:center;padding:24px;background:var(--ds-bg)\">{themed}</div>"
                    ),
                    title,
                    &palette,
                ),
                build_ok,
                build_ok,
            )
        }
        "markdown" => {
            let resolved: Vec<String> = media.values().cloned().collect();
            let rendered =
                render_markdown_article_with_resolved(body, ISOLATED_PREVIEW_CSP, &resolved);
            (
                wrap_html_preview_with_palette(&rendered, title, &palette),
                true,
                true,
            )
        }
        "deck" => match serde_json::from_str::<DeckDocument>(body) {
            // A deck that parses still renders (existing stored decks keep opening); the
            // validator's verdict only decides the reported build status.
            Ok(deck) => {
                let build_ok = agents_sandbox::validate_deck(&deck).is_ok();
                (
                    render_deck_html_with_palette_and_media(&deck, false, &palette, media),
                    build_ok,
                    build_ok,
                )
            }
            Err(err) => (
                wrap_html_preview_with_palette(
                    &format!(
                        "<pre style=\"padding:24px;color:#991b1b\">Invalid deck JSON: {}</pre>\
                         <script>try{{window.parent.postMessage({{source:'rantai-prism',type:'error',\
                         message:{}}},'*')}}catch(_){{}}</script>",
                        crate::escape_html(&err.to_string()),
                        serde_json::to_string(&format!("Invalid deck JSON: {err}"))
                            .unwrap_or_else(|_| "\"Invalid deck JSON\"".to_owned())
                    ),
                    title,
                    &palette,
                ),
                false,
                false,
            ),
        },
        // Motion has no generic preview: its source must only reach a pinned published proof.
        "motion" => return Err(ApiError::new(ErrorCode::NotFound)),
        _ => (
            wrap_html_preview_with_palette(
                &format!(
                    "<pre style=\"margin:0;padding:24px;font:13px/1.6 var(--ds-font-mono);\
                     white-space:pre-wrap;overflow-wrap:anywhere\">{}</pre>",
                    crate::escape_html(body)
                ),
                title,
                &palette,
            ),
            true,
            true,
        ),
    };

    if cacheable {
        cache_put(state, cache_key, html.clone());
    }
    Ok(CompiledPreview { html, build_ok })
}

/// The isolated preview response. Its build status travels in `X-Prism-Build-Status`, and a
/// failed build is never cacheable.
pub(crate) fn isolated_html_response(html: String, build_ok: bool) -> Response {
    let mut response = Html(html).into_response();
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(ISOLATED_PREVIEW_CSP),
    );
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("x-prism-build-status"),
        HeaderValue::from_static(if build_ok { "ok" } else { "failed" }),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if build_ok {
            "private, max-age=300"
        } else {
            "no-store"
        }),
    );
    response
}

fn infer_language(source: &str, entry_file: &str) -> CodeLanguage {
    let lower_file = entry_file.to_ascii_lowercase();
    if lower_file.ends_with(".ts") || lower_file.ends_with(".tsx") {
        return CodeLanguage::Typescript;
    }
    if lower_file.ends_with(".js") || lower_file.ends_with(".mjs") {
        return CodeLanguage::Javascript;
    }
    if lower_file.ends_with(".py") {
        return CodeLanguage::Python;
    }
    let trimmed = source.trim_start();
    if trimmed.contains("console.log(")
        || trimmed.starts_with("const ")
        || trimmed.starts_with("let ")
        || trimmed.starts_with("function ")
        || trimmed.contains("interface ")
    {
        if trimmed.contains(": string")
            || trimmed.contains(": number")
            || trimmed.contains("interface ")
        {
            CodeLanguage::Typescript
        } else {
            CodeLanguage::Javascript
        }
    } else {
        CodeLanguage::Python
    }
}

#[utoipa::path(
    get,
    path = "/v1/prisms/{id}/versions/{version}/render",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Prism UUID v7"),
        ("version" = i32, Path, description = "Immutable version number")
    ),
    responses(
        (status = 200, description = "Compiled zero-egress HTML bundle for sandboxed iframe", body = String),
        (status = 404, description = "Missing or ungranted prism/version")
    )
)]
async fn render_prism_version(
    State(state): State<AppState>,
    Path((id, version)): Path<(Uuid, i32)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let (kind, title, body_content, content_sha256, design_snapshot, pins) = {
            let mut tx = tenant_tx(&state, &principal).await?;
            authorize(
                &mut tx,
                &AuthzRequest {
                    user_id: principal.user_id,
                    feature_key: "prisms".to_owned(),
                    permission: "prism.view".to_owned(),
                    resource_kind: "prism".to_owned(),
                    resource_id: id,
                    required_level: AccessLevel::View,
                    target_org_unit_id: None,
                },
                ErrorCode::NotFound,
            )
            .await?;
            let row: (String, String, String, String, Option<Value>) = sqlx::query_as(
                "SELECT p.kind, p.title, v.body_content, v.content_sha256, v.design_snapshot_json \
                 FROM prisms p \
                 JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
                 WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL AND v.version = $3",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(id)
            .bind(version)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
            let pins =
                crate::routes_assets::render::load_version_pin_media(&mut tx, id, version).await?;
            tx.commit().await.map_err(|_| internal())?;
            let (kind, title, body, sha, design) = row;
            (kind, title, body, sha, design, pins)
        };
        // Recheck entitlement and pinned liveness on every render/download, before cache use.
        let prepared = crate::routes_assets::render::resolve_for_render(
            &state.storage,
            &pins,
            &kind,
            &body_content,
        )
        .await?;
        let compiled = compile_prism_html(
            &state,
            &kind,
            &title,
            &prepared.source,
            &content_sha256,
            design_snapshot.as_ref(),
            &prepared.media,
        )
        .await?;
        Ok(isolated_html_response(compiled.html, compiled.build_ok))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post,
    path = "/v1/prisms/{id}/run",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Prism UUID v7")),
    request_body = RunPrismCodeRequest,
    responses(
        (status = 200, description = "Sandboxed code execution output and generated files", body = RunPrismCodeResponse),
        (status = 400, description = "Empty code source"),
        (status = 404, description = "Missing or ungranted prism"),
        (status = 503, description = "Sandbox container runtime unavailable")
    )
)]
async fn run_prism_code(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<RunPrismCodeRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let has_override = body
            .source_override
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let (source, entry_file, stored_language): (String, Option<String>, Option<String>) = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let (perm, level) = if has_override {
                ("prism.edit", AccessLevel::Edit)
            } else {
                ("prism.view", AccessLevel::View)
            };
            authorize(
                &mut tx,
                &AuthzRequest {
                    user_id: principal.user_id,
                    feature_key: "prisms".to_owned(),
                    permission: perm.to_owned(),
                    resource_kind: "prism".to_owned(),
                    resource_id: id,
                    required_level: level,
                    target_org_unit_id: None,
                },
                ErrorCode::NotFound,
            )
            .await?;
            let row: (String, Option<String>, Option<String>) = match body.version {
                Some(ver) => sqlx::query_as(
                    "SELECT v.body_content, v.entry_file, v.language \
                     FROM prisms p \
                     JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
                     WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL AND v.version = $3",
                )
                .bind(principal.tenant_id.as_uuid())
                .bind(id)
                .bind(ver)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?
                .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?,
                None => sqlx::query_as(
                    "SELECT v.body_content, v.entry_file, v.language \
                     FROM prisms p \
                     JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
                       AND v.version = prism_current_version(p.tenant_id, p.id) \
                     WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
                )
                .bind(principal.tenant_id.as_uuid())
                .bind(id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?
                .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?,
            };
            tx.commit().await.map_err(|_| internal())?;
            (body.source_override.unwrap_or(row.0), row.1, row.2)
        };

        if source.trim().is_empty() || source.chars().count() > 250_000 {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        // The stored language wins for old inference; a caller may still name one for this run.
        // Rows from before the columns existed keep the source-based inference.
        let lang = body.language.unwrap_or_else(|| {
            super::prism_save::parse_stored_language(stored_language.as_deref())
                .unwrap_or_else(|| infer_language(&source, entry_file.as_deref().unwrap_or_default()))
        });

        let session_scope = match body.session_id.as_deref() {
            Some(raw) => Some(
                SandboxSessionScope::new(principal.tenant_id, principal.user_id, raw)
                    .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest))?,
            ),
            None => None,
        };

        // Execute strictly OUTSIDE TenantTx inside isolated CubeSandbox microVM (with optional
        // tenant-scoped session reuse + auto-pause) or hardened --network=none Docker container.
        let run = match session_scope.as_ref() {
            Some(scope) => {
                state
                    .sandbox
                    .run_code_in_session(scope, lang, &source, body.reset_session)
                    .await
            }
            None => state.sandbox.run_code(lang, &source).await,
        }
        .map_err(|_| ApiError::new(ErrorCode::SandboxUnavailable))?;

        // Persist any generated output files (e.g. PNG charts, CSVs) to S3 + chat_attachments
        // so downloads stay 100% tenant- and user-authorized via `/v1/files/{id}/content`.
        let mut is_partial = run.is_partial();
        let mut skipped_outputs: Vec<SkippedOutputDto> = run
            .skipped_outputs
            .into_iter()
            .take(MAX_REPORTED_SKIPS)
            .map(|s| SkippedOutputDto {
                filename: s.filename,
                reason: s.reason,
            })
            .collect();
        let is_incomplete = run.incomplete;
        let mut outputs = Vec::with_capacity(run.outputs.len());
        for out_file in run.outputs {
            let file_id = Uuid::now_v7();
            let key = format!(
                "tenants/{}/users/{}/sandbox/{}/{}",
                principal.tenant_id.as_uuid(),
                principal.user_id.as_uuid(),
                file_id,
                out_file.filename
            );
            let size_bytes = i64::try_from(out_file.bytes.len()).unwrap_or(0);
            if state
                .storage
                .put(&key, &out_file.bytes, &out_file.mime_type)
                .await
                .is_err()
            {
                is_partial = true;
                skipped_outputs.push(SkippedOutputDto::unsaved(out_file.filename));
                continue;
            }
            let kind_str = if out_file.mime_type.starts_with("image/") {
                "image"
            } else {
                "text"
            };
            let sha = {
                use sha2::{Digest, Sha256};
                let digest = Sha256::digest(&out_file.bytes);
                let mut hex = String::with_capacity(64);
                for byte in digest {
                    use std::fmt::Write as _;
                    let _ = write!(hex, "{byte:02x}");
                }
                hex
            };
            let mut tx = tenant_tx(&state, &principal).await?;
            let inserted = sqlx::query(
                "INSERT INTO chat_attachments \
                 (id, tenant_id, user_id, filename, mime_type, kind, byte_size, sha256, object_key, \
                  extracted_text, page_count) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, '', 1)",
            )
            .bind(file_id)
            .bind(principal.tenant_id.as_uuid())
            .bind(principal.user_id.as_uuid())
            .bind(&out_file.filename)
            .bind(&out_file.mime_type)
            .bind(kind_str)
            .bind(size_bytes)
            .bind(&sha)
            .bind(&key)
            .execute(tx.conn())
            .await;
            if inserted.is_ok() && tx.commit().await.is_ok() {
                outputs.push(PrismRunOutputDto {
                    file_id,
                    filename: out_file.filename,
                    mime_type: out_file.mime_type,
                    size_bytes,
                    content_url: format!("/v1/files/{file_id}/content"),
                });
            } else {
                is_partial = true;
                skipped_outputs.push(SkippedOutputDto::unsaved(out_file.filename));
            }
        }

        Ok(Json(RunPrismCodeResponse {
            exit_code: run.exit_code,
            timed_out: run.timed_out,
            duration_ms: run.duration_ms,
            language: lang.as_str().to_owned(),
            stdout: run.stdout,
            stderr: run.stderr,
            skipped_outputs,
            is_partial,
            is_incomplete,
            outputs,
            session_reused: Some(run.session_reused),
            backend: Some(run.backend),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(render_prism_version))
        .routes(routes!(run_prism_code))
}

#[cfg(test)]
mod tests {
    use axum::http::header;

    use super::super::dto::{RunPrismCodeResponse, SkippedOutputDto};
    use super::isolated_html_response;

    #[test]
    fn a_partial_run_reports_its_skipped_files_and_incomplete_state() {
        let response = RunPrismCodeResponse {
            exit_code: -1,
            timed_out: false,
            duration_ms: 12,
            language: "python".to_owned(),
            stdout: String::new(),
            stderr: String::new(),
            outputs: Vec::new(),
            session_reused: Some(false),
            backend: Some("cubesandbox".to_owned()),
            skipped_outputs: vec![SkippedOutputDto {
                filename: "big.png".to_owned(),
                reason: "too_large".to_owned(),
            }],
            is_partial: true,
            is_incomplete: true,
        };
        let wire = serde_json::to_value(&response).unwrap_or(serde_json::Value::Null);
        assert_eq!(
            wire.get("isPartial").and_then(|v| v.as_bool()),
            Some(true),
            "{wire}"
        );
        assert_eq!(
            wire.get("isIncomplete").and_then(|v| v.as_bool()),
            Some(true),
            "{wire}"
        );
        assert_eq!(
            wire.pointer("/skippedOutputs/0/reason")
                .and_then(|v| v.as_str()),
            Some("too_large"),
            "{wire}"
        );
        assert_eq!(
            wire.pointer("/skippedOutputs/0/filename")
                .and_then(|v| v.as_str()),
            Some("big.png"),
            "{wire}"
        );
    }

    #[test]
    fn a_failed_preview_says_failed_and_is_never_cached() {
        let response = isolated_html_response("<p>broken</p>".to_owned(), false);
        let headers = response.headers();
        assert_eq!(
            headers
                .get("x-prism-build-status")
                .and_then(|v| v.to_str().ok()),
            Some("failed")
        );
        assert_eq!(
            headers
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
    }

    #[test]
    fn a_successful_preview_says_ok_and_may_be_cached() {
        let response = isolated_html_response("<p>fine</p>".to_owned(), true);
        let headers = response.headers();
        assert_eq!(
            headers
                .get("x-prism-build-status")
                .and_then(|v| v.to_str().ok()),
            Some("ok")
        );
        assert_eq!(
            headers
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("private, max-age=300")
        );
    }
}
