//! Wave 3 — enterprise corpus connectors and idempotent sync runs.
//!
//! A sync is the only place callers hand us arbitrary corpus text to index, so every knob is
//! bounded: item count, item size, config payload size, and the run history returned. Idempotency is
//! enforced by a partial unique index on `(tenant, connector, idempotency_key)` rather than by a
//! check-then-insert, because two pods can replay the same key at the same instant.

use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, UserId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    CreateKbConnectorRequest, KbConnectorDto, KbConnectorRow, KbConnectorsResponse, KbSyncRunDto,
    KbSyncRunRow, KbSyncRunsResponse, SyncItemInput, TriggerKbSyncRequest,
};
use super::kb::require_kb;
use super::kb_evidence::{content_sha256, find_duplicate_doc};
use super::retrieval::caller_acl_principals;
use super::{invalid, not_found};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

const CONNECTOR_KINDS: &[&str] = &["url_crawl", "s3_bucket", "webhook_feed", "git_repo"];
const MAX_CONFIG_BYTES: usize = 8 * 1024;
const MAX_SYNC_ITEMS: usize = 200;
const MAX_SYNC_ITEM_CHARS: usize = 500_000;
const MAX_IDEMPOTENCY_KEY_CHARS: usize = 200;
const SYNC_RUN_HISTORY_LIMIT: i64 = 50;

const CONNECTOR_COLUMNS: &str = "id, kb_id, kind, name, config_json, schedule_cron, status, \
     last_sync_at, last_error, created_at, updated_at";
const RUN_COLUMNS: &str = "id, connector_id, kb_id, idempotency_key, status, items_total, \
     items_indexed, items_deduped, items_failed, error_summary, started_at, finished_at";

/// The host of the configured `url`, the only part of a connector's configuration that is ever sent
/// back: the rest of the URL and every other key may hold a credential.
fn source_host(config: &Value) -> Option<String> {
    let url = url::Url::parse(config.get("url")?.as_str()?.trim()).ok()?;
    url.host_str()
        .filter(|host| !host.is_empty())
        .map(str::to_owned)
}

fn connector_dto(row: KbConnectorRow) -> KbConnectorDto {
    KbConnectorDto {
        id: row.id,
        kb_id: row.kb_id,
        kind: row.kind,
        name: row.name,
        source_host: source_host(&row.config_json),
        schedule_cron: row.schedule_cron,
        status: row.status,
        last_sync_at: row.last_sync_at.map(format_iso_utc),
        last_error: row.last_error,
        created_at: format_iso_utc(row.created_at),
        updated_at: format_iso_utc(row.updated_at),
    }
}

fn run_dto(row: KbSyncRunRow) -> KbSyncRunDto {
    KbSyncRunDto {
        id: row.id,
        connector_id: row.connector_id,
        kb_id: row.kb_id,
        idempotency_key: row.idempotency_key,
        status: row.status,
        items_total: row.items_total,
        items_indexed: row.items_indexed,
        items_deduped: row.items_deduped,
        items_failed: row.items_failed,
        error_summary: row.error_summary,
        started_at: format_iso_utc(row.started_at),
        finished_at: row.finished_at.map(format_iso_utc),
    }
}

/// Normalizes an optional cron/idempotency string: blank becomes `None` rather than `""`, so a
/// partial unique index on a nullable column is not defeated by empty strings.
fn optional_key(raw: Option<&str>, max_chars: usize) -> Result<Option<String>, ApiError> {
    let Some(value) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if value.chars().count() > max_chars || value.contains('\0') {
        return Err(invalid());
    }
    Ok(Some(value.to_owned()))
}

#[utoipa::path(
    get, path = "/v1/kb/{id}/connectors", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = KbConnectorsResponse), (status = 404))
)]
async fn list_connectors(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::View).await?;
        let rows: Vec<KbConnectorRow> = sqlx::query_as(&format!(
            "SELECT {CONNECTOR_COLUMNS} FROM kb_connectors WHERE kb_id = $1 \
             ORDER BY created_at DESC, id DESC LIMIT 200"
        ))
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(KbConnectorsResponse {
            data: rows.into_iter().map(connector_dto).collect(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/kb/{id}/connectors", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = CreateKbConnectorRequest,
    responses((status = 201, body = KbConnectorDto), (status = 400), (status = 403), (status = 404))
)]
async fn create_connector(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateKbConnectorRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let name = body.name.trim();
        if !CONNECTOR_KINDS.contains(&body.kind.as_str())
            || name.is_empty()
            || name.chars().count() > 200
            || name.contains('\0')
        {
            return Err(invalid());
        }
        let config = body.config_json.unwrap_or_else(|| serde_json::json!({}));
        if !config.is_object() {
            return Err(invalid());
        }
        // Serialized size, not key count: a small map of huge strings is still a huge payload.
        let config_bytes = serde_json::to_vec(&config).map_err(|_| invalid())?;
        if config_bytes.len() > MAX_CONFIG_BYTES {
            return Err(invalid());
        }
        let schedule = optional_key(body.schedule_cron.as_deref(), 96)?;

        let connector_id = Uuid::now_v7();
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        let row: KbConnectorRow = sqlx::query_as(&format!(
            "INSERT INTO kb_connectors \
               (id, tenant_id, kb_id, kind, name, config_json, schedule_cron, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING {CONNECTOR_COLUMNS}"
        ))
        .bind(connector_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(&body.kind)
        .bind(name)
        .bind(&config)
        .bind(&schedule)
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        record_connector_audit(
            &mut tx,
            principal.user_id,
            id,
            "kb.connector.created",
            serde_json::json!({ "connectorId": connector_id, "kind": row.kind, "name": row.name }),
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::CREATED, Json(connector_dto(row))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/kb/{id}/connectors/{connectorId}", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("connectorId" = Uuid, Path)),
    responses((status = 204), (status = 403), (status = 404))
)]
async fn delete_connector(
    State(state): State<AppState>,
    Path((id, connector_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        // Scoped by `kb_id`, so a connector id from another KB in the same tenant is a 404.
        let deleted: Option<(Uuid,)> =
            sqlx::query_as("DELETE FROM kb_connectors WHERE kb_id = $1 AND id = $2 RETURNING id")
                .bind(id)
                .bind(connector_id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
        if deleted.is_none() {
            return Err(not_found());
        }
        record_connector_audit(
            &mut tx,
            principal.user_id,
            id,
            "kb.connector.deleted",
            serde_json::json!({ "connectorId": connector_id }),
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// One validated, hashed sync item ready to index.
struct PreparedItem {
    title: String,
    filename: String,
    content_text: String,
    doc_key: Option<String>,
    doc_version: Option<String>,
    sha: String,
}

fn prepare_item(item: &SyncItemInput) -> Option<PreparedItem> {
    let title = item.title.trim();
    let content = &item.content_text;
    if title.is_empty()
        || title.chars().count() > 200
        || title.contains('\0')
        || content.trim().is_empty()
        || content.chars().count() > MAX_SYNC_ITEM_CHARS
        || content.contains('\0')
    {
        return None;
    }
    let filename = item
        .filename
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains('\\') && !s.contains('\0'))
        .map(|s| s.chars().take(255).collect::<String>())
        .unwrap_or_else(|| format!("{}.md", title.replace(' ', "-")));
    // `?` (not `.ok().flatten()`): an over-long key makes the item invalid instead of silently
    // dropping metadata the caller believes it sent.
    Some(PreparedItem {
        title: title.to_owned(),
        filename,
        content_text: content.clone(),
        doc_key: optional_key(item.doc_key.as_deref(), 200).ok()?,
        doc_version: optional_key(item.doc_version.as_deref(), 100).ok()?,
        sha: content_sha256(content),
    })
}

#[utoipa::path(
    post, path = "/v1/kb/{id}/connectors/{connectorId}/sync", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("connectorId" = Uuid, Path)),
    request_body = TriggerKbSyncRequest,
    responses(
        (status = 200, body = KbSyncRunDto),
        (status = 400), (status = 403), (status = 404)
    )
)]
async fn trigger_sync(
    State(state): State<AppState>,
    Path((id, connector_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<TriggerKbSyncRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let idem = optional_key(body.idempotency_key.as_deref(), MAX_IDEMPOTENCY_KEY_CHARS)?;
        let items = body.items.unwrap_or_default();
        if items.len() > MAX_SYNC_ITEMS {
            return Err(invalid());
        }

        // A replayed key must return the SAME run and index nothing. The lookup happens only after
        // the KB Edit check below, so a caller without access cannot probe another KB's runs.
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        if let Some(prev) = select_run_by_key(&mut tx, id, connector_id, idem.as_deref()).await? {
            tx.commit().await.map_err(|_| internal())?;
            return Ok(Json(run_dto(prev)).into_response());
        }
        let connector: Option<(String,)> =
            sqlx::query_as("SELECT kind FROM kb_connectors WHERE kb_id = $1 AND id = $2")
                .bind(id)
                .bind(connector_id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
        let connector_kind = connector.ok_or_else(not_found)?.0;
        let principals =
            caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id)
                .await?;

        let run_id = Uuid::now_v7();
        let insert = sqlx::query(&format!(
            "INSERT INTO kb_sync_runs \
               (id, tenant_id, connector_id, kb_id, idempotency_key, status, items_total) \
             VALUES ($1, $2, $3, $4, $5, 'running', $6) RETURNING {RUN_COLUMNS}"
        ))
        .bind(run_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(connector_id)
        .bind(id)
        .bind(&idem)
        .bind(i32::try_from(items.len()).unwrap_or(i32::MAX))
        .fetch_optional(tx.conn())
        .await;
        match insert {
            Ok(_) => {}
            Err(err)
                if err
                    .as_database_error()
                    .is_some_and(|e| e.is_unique_violation()) =>
            {
                // Two callers raced the same key. Drop our transaction (never commit a half-run),
                // re-authorize, and answer with the run the winner created.
                drop(tx);
                let mut tx = tenant_tx(&state, &principal).await?;
                require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
                let existing = select_run_by_key(&mut tx, id, connector_id, idem.as_deref())
                    .await?
                    .ok_or_else(internal)?;
                tx.commit().await.map_err(|_| internal())?;
                return Ok(Json(run_dto(existing)).into_response());
            }
            Err(_) => return Err(internal()),
        }

        let mut indexed = 0i32;
        let mut deduped = 0i32;
        let mut failed = 0i32;
        let mut errors: Vec<String> = Vec::new();
        for (position, item) in items.iter().enumerate() {
            let Some(prepared) = prepare_item(item) else {
                failed += 1;
                if errors.len() < 3 {
                    errors.push(format!("item {position}: invalid title or content"));
                }
                continue;
            };
            // Exact-duplicate content in the same KB is counted, not re-indexed: the corpus keeps
            // one copy and the run records what it skipped. A copy the caller may not read is not
            // counted: the run would tell them that the text is there.
            if find_duplicate_doc(&mut tx, id, &prepared.sha, &principals)
                .await?
                .is_some()
            {
                deduped += 1;
                continue;
            }
            let inserted = sqlx::query(
                "INSERT INTO kb_documents \
                   (id, tenant_id, kb_id, title, source_type, filename, content_text, page_count, \
                    status, doc_key, doc_version, content_sha256) \
                 VALUES ($1, $2, $3, $4, 'document', $5, $6, 1, 'ready', $7, $8, $9)",
            )
            .bind(Uuid::now_v7())
            .bind(principal.tenant_id.as_uuid())
            .bind(id)
            .bind(&prepared.title)
            .bind(&prepared.filename)
            .bind(&prepared.content_text)
            .bind(&prepared.doc_key)
            .bind(&prepared.doc_version)
            .bind(&prepared.sha)
            .execute(tx.conn())
            .await;
            match inserted {
                Ok(_) => indexed += 1,
                Err(_) => {
                    failed += 1;
                    if errors.len() < 3 {
                        errors.push(format!("item {position}: index failed"));
                    }
                }
            }
        }

        // Zero items is a valid crawl outcome, not a failure: only an item that could not be read
        // makes the run `failed`, and a partial read makes it `partial`.
        let status = if failed == 0 {
            "completed"
        } else if indexed > 0 || deduped > 0 {
            "partial"
        } else {
            "failed"
        };
        let error_summary = if errors.is_empty() {
            None
        } else {
            Some(errors.join("; "))
        };
        let row: KbSyncRunRow = sqlx::query_as(&format!(
            "UPDATE kb_sync_runs SET status = $2, items_indexed = $3, items_deduped = $4, \
                    items_failed = $5, error_summary = $6, finished_at = now() \
             WHERE id = $1 RETURNING {RUN_COLUMNS}"
        ))
        .bind(run_id)
        .bind(status)
        .bind(indexed)
        .bind(deduped)
        .bind(failed)
        .bind(&error_summary)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        sqlx::query(
            "UPDATE kb_connectors SET status = $3, last_sync_at = now(), last_error = $4, \
                    updated_at = now() WHERE kb_id = $1 AND id = $2",
        )
        .bind(id)
        .bind(connector_id)
        .bind(if status == "failed" { "error" } else { "idle" })
        .bind(&error_summary)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        record_connector_audit(
            &mut tx,
            principal.user_id,
            id,
            "kb.connector.synced",
            serde_json::json!({
                "connectorId": connector_id,
                "connectorKind": connector_kind,
                "runId": run_id,
                "status": status,
                "itemsIndexed": indexed,
                "itemsDeduped": deduped,
                "itemsFailed": failed,
            }),
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(run_dto(row)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

async fn select_run_by_key(
    tx: &mut TenantTx<'_>,
    kb_id: Uuid,
    connector_id: Uuid,
    key: Option<&str>,
) -> Result<Option<KbSyncRunRow>, ApiError> {
    let Some(key) = key else {
        return Ok(None);
    };
    sqlx::query_as(&format!(
        "SELECT {RUN_COLUMNS} FROM kb_sync_runs \
         WHERE kb_id = $1 AND connector_id = $2 AND idempotency_key = $3"
    ))
    .bind(kb_id)
    .bind(connector_id)
    .bind(key)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

#[utoipa::path(
    get, path = "/v1/kb/{id}/connectors/{connectorId}/runs", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("connectorId" = Uuid, Path)),
    responses((status = 200, body = KbSyncRunsResponse), (status = 404))
)]
async fn list_sync_runs(
    State(state): State<AppState>,
    Path((id, connector_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::View).await?;
        let exists: Option<(Uuid,)> =
            sqlx::query_as("SELECT id FROM kb_connectors WHERE kb_id = $1 AND id = $2")
                .bind(id)
                .bind(connector_id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?;
        if exists.is_none() {
            return Err(not_found());
        }
        let rows: Vec<KbSyncRunRow> = sqlx::query_as(&format!(
            "SELECT {RUN_COLUMNS} FROM kb_sync_runs \
             WHERE kb_id = $1 AND connector_id = $2 ORDER BY started_at DESC, id DESC LIMIT $3"
        ))
        .bind(id)
        .bind(connector_id)
        .bind(SYNC_RUN_HISTORY_LIMIT)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(KbSyncRunsResponse {
            data: rows.into_iter().map(run_dto).collect(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

async fn record_connector_audit(
    tx: &mut TenantTx<'_>,
    actor: UserId,
    kb_id: Uuid,
    action: &str,
    metadata: Value,
) -> Result<(), ApiError> {
    AuditStore::record(
        tx,
        &AuditRecordInput {
            actor_user_id: Some(actor),
            action: action.to_owned(),
            resource_kind: "kb".to_owned(),
            resource_id: Some(kb_id),
            outcome: AuditOutcome::Allowed,
            ip_addr: None,
            request_id: request_id::current(),
            metadata,
        },
    )
    .await
    .map_err(|_| internal())?;
    Ok(())
}

/// Runs are newest-first; `KbSyncRunDto` timestamps are formatted, so ordering is asserted on the
/// raw rows in `it_kb_wave2_3` rather than re-derived here.
pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_connectors, create_connector))
        .routes(routes!(delete_connector))
        .routes(routes!(trigger_sync))
        .routes(routes!(list_sync_runs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_host_of_a_configured_url_is_shown() {
        for (config, host) in [
            (
                json!({ "url": "https://docs.example.test/a?token=s" }),
                Some("docs.example.test"),
            ),
            (
                json!({ "url": " https://user:pw@git.example.test:8443/r.git#f " }),
                Some("git.example.test"),
            ),
            (json!({ "url": "s3://bucket/key" }), Some("bucket")),
            (json!({ "url": "git@git.example.test:org/repo" }), None),
            (json!({ "url": "secret" }), None),
            (json!({ "url": "mailto:a@example.test" }), None),
            (json!({ "url": 7, "token": "https://t.example.test" }), None),
            (json!({}), None),
        ] {
            assert_eq!(source_host(&config).as_deref(), host, "{config}");
        }
    }
}
