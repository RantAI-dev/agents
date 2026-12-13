//! The server's side of `kb_deletion_outbox`: whatever removes the last name of something that
//! `rantai-kb` holds queues it here, in the same transaction.
//!
//! Queueing is the promise. [`finish_now`] then tries at once, so that a deleted document is usually
//! gone when the response arrives, and the worker finishes what is left.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kernel::ApiError;
use agents_worker::kb_deletions::{DeletionReport, Pick, drain_tenant};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::KbReconcileResponse;
use super::kb::require_kb;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

/// Queues the remote copy of one document.
pub(super) async fn queue_document(
    tx: &mut TenantTx<'_>,
    kb_id: Uuid,
    doc_id: Uuid,
    external_kb_id: &str,
    external_doc_id: &str,
) -> Result<Uuid, ApiError> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO kb_deletion_outbox \
           (id, tenant_id, resource_kind, local_id, kb_id, external_kb_id, external_doc_id) \
         VALUES ($1, $2, 'document', $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(tx.tenant_id().as_uuid())
    .bind(doc_id)
    .bind(kb_id)
    .bind(external_kb_id)
    .bind(external_doc_id)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(id)
}

/// Queues the remote collection of a knowledge base and the remote copy of each of its documents:
/// nothing says that the service deletes the documents with their collection. Called before the base
/// is deleted. Returns the entry of the collection, if there is one.
pub(super) async fn queue_kb(tx: &mut TenantTx<'_>, kb_id: Uuid) -> Result<Option<Uuid>, ApiError> {
    let tenant = tx.tenant_id().as_uuid();
    // Locked, so that a document stored right now is either queued below or refused: it would
    // otherwise disappear with the base, and its remote copy would stay.
    sqlx::query("SELECT 1 FROM knowledge_base_refs WHERE tenant_id = $1 AND id = $2 FOR UPDATE")
        .bind(tenant)
        .bind(kb_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
    let collection: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO kb_deletion_outbox \
           (id, tenant_id, resource_kind, local_id, kb_id, external_kb_id) \
         SELECT $3, tenant_id, 'kb', id, id, external_kb_id FROM knowledge_base_refs \
         WHERE tenant_id = $1 AND id = $2 AND backend_kind = 'rantai_kb' \
         RETURNING id",
    )
    .bind(tenant)
    .bind(kb_id)
    .bind(Uuid::now_v7())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    sqlx::query(
        "INSERT INTO kb_deletion_outbox \
           (id, tenant_id, resource_kind, local_id, kb_id, external_kb_id, external_doc_id) \
         SELECT uuidv7(), d.tenant_id, 'document', d.id, d.kb_id, k.external_kb_id, \
                d.external_doc_id \
         FROM kb_documents d \
         JOIN knowledge_base_refs k ON k.tenant_id = d.tenant_id AND k.id = d.kb_id \
         WHERE d.tenant_id = $1 AND d.kb_id = $2 AND d.external_doc_id IS NOT NULL",
    )
    .bind(tenant)
    .bind(kb_id)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(collection)
}

/// Tries committed entries at once. What does not go through stays queued for the worker, so there
/// is nothing to tell the caller.
pub(super) async fn finish_now(
    state: &AppState,
    principal: &Principal,
    pick: Pick,
) -> DeletionReport {
    let (Some(pool), Some(service)) = (&state.db, &state.rantai_kb) else {
        return DeletionReport::default();
    };
    match drain_tenant(pool, service, principal.tenant_id, pick).await {
        Ok(report) => report,
        Err(error) => {
            tracing::error!(error = %error, "queued remote deletions could not be tried");
            DeletionReport::default()
        }
    }
}

/// Removes a remote copy that no row of ours names.
pub(super) async fn discard_remote(
    state: &AppState,
    principal: &Principal,
    kb_id: Uuid,
    doc_id: Uuid,
    external_kb_id: &str,
    external_doc_id: &str,
) {
    let queued = async {
        let mut tx = tenant_tx(state, principal).await?;
        let entry = queue_document(&mut tx, kb_id, doc_id, external_kb_id, external_doc_id).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok::<_, ApiError>(entry)
    }
    .await;
    match queued {
        Ok(entry) => {
            finish_now(state, principal, Pick::Entry(entry)).await;
        }
        Err(_) => {
            tracing::error!(document_id = %doc_id, "a remote document is left without an owner");
        }
    }
}

#[utoipa::path(
    post, path = "/v1/kb/{id}/reconcile", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = KbReconcileResponse), (status = 403), (status = 404))
)]
async fn reconcile_deletions(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        tx.commit().await.map_err(|_| internal())?;

        let report = finish_now(&state, &principal, Pick::KnowledgeBase(id)).await;

        let mut tx = tenant_tx(&state, &principal).await?;
        let remaining: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM kb_deletion_outbox \
             WHERE tenant_id = $1 AND kb_id = $2 AND completed_at IS NULL",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let count = |entries: u64| i64::try_from(entries).unwrap_or(i64::MAX);
        Ok(Json(KbReconcileResponse {
            processed: count(report.deleted.saturating_add(report.failed)),
            succeeded: count(report.deleted),
            remaining,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(reconcile_deletions))
}
