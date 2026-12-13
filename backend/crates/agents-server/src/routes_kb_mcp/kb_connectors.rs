//! Wave 3 — enterprise corpus connectors and idempotent sync runs.
//!
//! Nothing here fetches from a source. A connector is fed by whoever pushes items to it, and what
//! could only work by crawling or on a schedule is refused instead of reported as done. Rows of such
//! connectors from before can still be read, fed and deleted.
//!
//! A sync is the only place callers hand us arbitrary corpus text to index, so every knob is
//! bounded: item count, item size, config payload size, and the run history returned. Idempotency is
//! enforced by a partial unique index on `(tenant, connector, idempotency_key)` rather than by a
//! check-then-insert, because two pods can replay the same key at the same instant.

use std::collections::HashMap;

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, FieldError, UserId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use tokio::task::JoinSet;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    CreateKbConnectorRequest, KbConnectorDto, KbConnectorRow, KbConnectorsResponse, KbSyncRunDto,
    KbSyncRunRow, KbSyncRunsResponse, SyncItemInput, TriggerKbSyncRequest,
};
use super::kb::require_kb;
use super::kb_deletion_queue::discard_remote;
use super::kb_evidence::{content_sha256, find_duplicate_doc};
use super::kb_indexing::{
    Engine, KbBackend, NewDocument, StoredItem, index_text, store_item, to_the_end,
};
use super::retrieval::caller_acl_principals;
use super::{invalid, not_found};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

/// Kinds that take pushed items.
const PUSH_KINDS: &[&str] = &["webhook_feed"];
/// Kinds that would need a crawler.
const CRAWL_KINDS: &[&str] = &["url_crawl", "s3_bucket", "git_repo"];
/// Items of one run that are indexed at the same time.
const SYNC_CONCURRENCY: usize = 4;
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
        let kind = body.kind.as_str();
        if !(PUSH_KINDS.contains(&kind) || CRAWL_KINDS.contains(&kind))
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
        let mut unsupported = Vec::new();
        if CRAWL_KINDS.contains(&kind) {
            unsupported.push(FieldError::new(
                "/kind",
                "crawling_not_available",
                "Sources are not crawled. Use webhook_feed and push the items to it.",
            ));
        }
        if schedule.is_some() {
            unsupported.push(FieldError::new(
                "/scheduleCron",
                "schedule_not_available",
                "Scheduled syncs are not available. Push the items when they change.",
            ));
        }
        if !unsupported.is_empty() {
            return Err(ApiError::invalid(unsupported));
        }

        let connector_id = Uuid::now_v7();
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        let row: KbConnectorRow = sqlx::query_as(&format!(
            "INSERT INTO kb_connectors \
               (id, tenant_id, kb_id, kind, name, config_json, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING {CONNECTOR_COLUMNS}"
        ))
        .bind(connector_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(&body.kind)
        .bind(name)
        .bind(&config)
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

fn prepare_item(item: SyncItemInput) -> Option<NewDocument> {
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
    Some(NewDocument {
        id: Uuid::now_v7(),
        title: title.to_owned(),
        source_type: "document".to_owned(),
        filename,
        doc_key: optional_key(item.doc_key.as_deref(), 200).ok()?,
        doc_version: optional_key(item.doc_version.as_deref(), 100).ok()?,
        content_text: item.content_text,
        is_text_complete: true,
        page_count: 1,
        effective_from: None,
        effective_to: None,
        acl_principals: Vec::new(),
        table_privacy: None,
    })
}

/// What becomes of one pushed item.
enum Plan {
    Invalid,
    /// The base has this text already.
    Known,
    /// The same text as an earlier item of this run, whose fate it shares.
    CopyOf(usize),
    Index(Box<NewDocument>),
}

/// Exact duplicates are counted, not indexed: the corpus keeps one copy and the run records what it
/// skipped. A copy the caller may not read is not counted: the run would tell them that the text is
/// there.
async fn plan_items(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    kb_id: Uuid,
    items: Vec<SyncItemInput>,
) -> Result<Vec<Plan>, ApiError> {
    let principals =
        caller_acl_principals(tx, principal.tenant_id.as_uuid(), principal.user_id).await?;
    let mut first_with: HashMap<String, usize> = HashMap::new();
    let mut plans = Vec::with_capacity(items.len());
    for (position, item) in items.into_iter().enumerate() {
        let Some(document) = prepare_item(item) else {
            plans.push(Plan::Invalid);
            continue;
        };
        let sha = content_sha256(&document.content_text);
        let plan = if let Some(first) = first_with.get(&sha) {
            Plan::CopyOf(*first)
        } else if find_duplicate_doc(tx, kb_id, &sha, &principals)
            .await?
            .is_some()
        {
            Plan::Known
        } else {
            first_with.insert(sha, position);
            Plan::Index(Box::new(document))
        };
        plans.push(plan);
    }
    Ok(plans)
}

/// How indexing one item ended.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemEnd {
    Indexed,
    /// Another push stored the same text first.
    Known,
    Failed,
}

/// Indexes one item like any other document. One the service refused is not kept, because whoever
/// pushed it is told and can push it again. One that no service was asked about is kept as failed,
/// so that its text waits for the service.
async fn index_item(
    state: &AppState,
    principal: &Principal,
    (kb_id, connector_id): (Uuid, Uuid),
    backend: &KbBackend,
    document: &NewDocument,
) -> ItemEnd {
    let indexed = index_text(state, backend, document).await;
    let has_failed = indexed.status == "failed";
    if has_failed && !matches!(backend.engine(state), Engine::Away) {
        if let Some(remote) = &indexed.external_doc_id {
            discard_remote(state, principal, kb_id, document.id, remote).await;
        }
        return ItemEnd::Failed;
    }
    let feed = (kb_id, connector_id);
    match store_item(state, principal, feed, document, indexed).await {
        Ok(StoredItem::Known) => ItemEnd::Known,
        Ok(StoredItem::Added) if !has_failed => ItemEnd::Indexed,
        Ok(StoredItem::Added) | Err(_) => ItemEnd::Failed,
    }
}

#[derive(Default)]
struct Tally {
    indexed: i32,
    deduped: i32,
    failed: i32,
    errors: Vec<String>,
}

impl Tally {
    fn fail(&mut self, position: usize, reason: &str) {
        self.failed += 1;
        if self.errors.len() < 3 {
            self.errors.push(format!("item {position}: {reason}"));
        }
    }

    fn status(&self) -> &'static str {
        if self.failed == 0 {
            "completed"
        } else if self.indexed > 0 || self.deduped > 0 {
            "partial"
        } else {
            "failed"
        }
    }
}

async fn index_items(
    state: &AppState,
    principal: &Principal,
    feed: (Uuid, Uuid),
    backend: &KbBackend,
    plans: Vec<Plan>,
) -> Tally {
    let mut ends: HashMap<usize, ItemEnd> = HashMap::new();
    let mut tally = Tally::default();
    let mut running: JoinSet<(usize, ItemEnd)> = JoinSet::new();
    let mut rest: Vec<(usize, Plan)> = Vec::new();
    for (position, plan) in plans.into_iter().enumerate() {
        let Plan::Index(document) = plan else {
            rest.push((position, plan));
            continue;
        };
        // For the count below.
        rest.push((position, Plan::CopyOf(position)));
        if running.len() >= SYNC_CONCURRENCY
            && let Some(Ok((done, end))) = running.join_next().await
        {
            ends.insert(done, end);
        }
        let (state, principal, backend) = (state.clone(), *principal, backend.clone());
        running.spawn(async move {
            let end = index_item(&state, &principal, feed, &backend, &document).await;
            (position, end)
        });
    }
    while let Some(done) = running.join_next().await {
        ends.extend(done.ok());
    }
    for (position, plan) in rest {
        match plan {
            Plan::Invalid => tally.fail(position, "invalid title or content"),
            // An item whose task ended early has no end.
            Plan::CopyOf(first) => match ends.get(&first) {
                None | Some(ItemEnd::Failed) => tally.fail(position, "index failed"),
                Some(ItemEnd::Indexed) if first == position => tally.indexed += 1,
                Some(ItemEnd::Indexed | ItemEnd::Known) => tally.deduped += 1,
            },
            Plan::Known | Plan::Index(_) => tally.deduped += 1,
        }
    }
    tally
}

/// A run whose server went away would be `running` forever.
async fn close_stale_runs(tx: &mut TenantTx<'_>, connector_id: Uuid) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE kb_sync_runs \
         SET status = 'failed', error_summary = 'The sync was interrupted.', finished_at = now() \
         WHERE tenant_id = $1 AND connector_id = $2 AND status = 'running' \
           AND started_at < now() - interval '1 hour'",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(connector_id)
    .execute(tx.conn())
    .await
    .map(|_| ())
    .map_err(|_| internal())
}

struct SyncRequest {
    kb_id: Uuid,
    connector_id: Uuid,
    key: Option<String>,
    items: Vec<SyncItemInput>,
}

/// Records the run, indexes the items with no transaction open, and records how it went.
async fn sync(
    state: AppState,
    principal: Principal,
    request: SyncRequest,
) -> Result<KbSyncRunRow, ApiError> {
    let (id, connector_id) = (request.kb_id, request.connector_id);
    let mut tx = tenant_tx(&state, &principal).await?;
    let backend = KbBackend::editable(&mut tx, &principal, id).await?;
    let connector: Option<(String,)> =
        sqlx::query_as("SELECT kind FROM kb_connectors WHERE kb_id = $1 AND id = $2")
            .bind(id)
            .bind(connector_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
    let connector_kind = connector.ok_or_else(not_found)?.0;
    if request.items.is_empty() {
        return Err(ApiError::invalid(vec![FieldError::new(
            "/items",
            "items_required",
            "Send the items to index. They are not fetched from the source.",
        )]));
    }
    close_stale_runs(&mut tx, connector_id).await?;

    // A replayed key must return the SAME run and index nothing. The lookup happens only after the
    // KB Edit check above, so a caller without access cannot probe another KB's runs.
    let key = request.key.as_deref();
    if let Some(prev) = select_run_by_key(&mut tx, id, connector_id, key).await? {
        tx.commit().await.map_err(|_| internal())?;
        return Ok(prev);
    }
    let run_id = Uuid::now_v7();
    let total = i32::try_from(request.items.len()).unwrap_or(i32::MAX);
    let inserted = sqlx::query(
        "INSERT INTO kb_sync_runs \
           (id, tenant_id, connector_id, kb_id, idempotency_key, status, items_total) \
         VALUES ($1, $2, $3, $4, $5, 'running', $6)",
    )
    .bind(run_id)
    .bind(principal.tenant_id.as_uuid())
    .bind(connector_id)
    .bind(id)
    .bind(key)
    .bind(total)
    .execute(tx.conn())
    .await;
    if let Err(err) = inserted {
        if !err
            .as_database_error()
            .is_some_and(|e| e.is_unique_violation())
        {
            return Err(internal());
        }
        // Two callers raced the same key. Drop our transaction (never commit a half-run),
        // re-authorize, and answer with the run the winner created.
        drop(tx);
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        let existing = select_run_by_key(&mut tx, id, connector_id, key)
            .await?
            .ok_or_else(internal)?;
        tx.commit().await.map_err(|_| internal())?;
        return Ok(existing);
    }
    let plans = plan_items(&mut tx, &principal, id, request.items).await?;
    tx.commit().await.map_err(|_| internal())?;

    let tally = index_items(&state, &principal, (id, connector_id), &backend, plans).await;

    let status = tally.status();
    let error_summary = (!tally.errors.is_empty()).then(|| tally.errors.join("; "));
    let mut tx = tenant_tx(&state, &principal).await?;
    let row: KbSyncRunRow = sqlx::query_as(&format!(
        "UPDATE kb_sync_runs SET status = $2, items_indexed = $3, items_deduped = $4, \
                items_failed = $5, error_summary = $6, finished_at = now() \
         WHERE id = $1 RETURNING {RUN_COLUMNS}"
    ))
    .bind(run_id)
    .bind(status)
    .bind(tally.indexed)
    .bind(tally.deduped)
    .bind(tally.failed)
    .bind(&error_summary)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?
    // The connector was deleted in the meantime, and its runs with it.
    .ok_or_else(not_found)?;
    // A run that brought nothing in is not a sync.
    sqlx::query(
        "UPDATE kb_connectors SET status = $3, last_error = $4, updated_at = now(), \
                last_sync_at = CASE WHEN $5 THEN now() ELSE last_sync_at END \
         WHERE kb_id = $1 AND id = $2",
    )
    .bind(id)
    .bind(connector_id)
    .bind(if status == "failed" { "error" } else { "idle" })
    .bind(&error_summary)
    .bind(status != "failed")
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
            "itemsIndexed": tally.indexed,
            "itemsDeduped": tally.deduped,
            "itemsFailed": tally.failed,
        }),
    )
    .await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(row)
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
        let request = SyncRequest {
            kb_id: id,
            connector_id,
            key: optional_key(body.idempotency_key.as_deref(), MAX_IDEMPOTENCY_KEY_CHARS)?,
            items: body.items.unwrap_or_default(),
        };
        if request.items.len() > MAX_SYNC_ITEMS {
            return Err(invalid());
        }
        let run = to_the_end(sync(state, principal, request)).await?;
        Ok(Json(run_dto(run)).into_response())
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
        close_stale_runs(&mut tx, connector_id).await?;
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
