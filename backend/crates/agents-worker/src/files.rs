//! Deletion of files: the rows nobody can reach any more, and then the stored objects.
//!
//! The two halves meet in `object_deletions`. Database triggers write a key there in the transaction
//! that removes or replaces its row, whatever removed it, so a key is never lost between PostgreSQL
//! and the object store. [`delete_objects`] then works through that queue: claim, delete from the
//! store with no transaction open, and forget the key only once the store has confirmed.
//!
//! A missing object counts as deleted, so a key is only ever finished against the store it was queued
//! for. Keys of a store that was replaced wait until a worker runs on that store.
//!
//! A tenant under legal hold keeps both its rows and its objects until the hold ends.

use std::time::Duration;

use agents_db::{DbPool, TenantTx};
use agents_kernel::{ErrorCode, TenantId};
use agents_storage::ObjectStore;
use tracing::instrument;
use uuid::Uuid;

use crate::WorkerError;

/// Where a store keeps the id that `object_store_identities` names.
const STORE_ID_KEY: &str = "system/store-id";

/// Held by the server that is registering its store.
const REGISTER_LOCK: i64 = 5_100_051;
/// How long a store may take to say its id and to keep a new one. Shorter than the 10 seconds after
/// which PostgreSQL ends an idle transaction of the API role, which would let go of the lock while
/// the store is still being marked.
const MARK_TIMEOUT: Duration = Duration::from_secs(5);

/// Rows deleted per table, tenant and sweep, so one huge project cannot outlast the statement
/// timeout. The rest goes in the next sweep.
const PURGE_LIMIT: i64 = 1_000;

const CLAIM_LIMIT: i64 = 100;
/// Longer than a batch can take when every request runs into the store's 30-second timeout, so a
/// live worker never loses its lease to another.
const LEASE_SECS: i64 = 3_600;

/// Rows no longer reachable through the product. Nothing restores a deleted chat, project or agent,
/// so their files go with them. A suspended member can be let back in, so that photo stays.
const PURGE_STATEMENTS: [&str; 5] = [
    // Assets whose last scope binding is gone and which no saved version pins, no live lease
    // and no retention hold still need. Revoked assets become eligible once pins are released;
    // a pinned asset is never deleted here. Re-running deletes nothing and is safe.
    "DELETE FROM assets WHERE (tenant_id, id) IN ( \
       SELECT a.tenant_id, a.id FROM assets a \
       WHERE (a.lease_until IS NULL OR a.lease_until <= now()) \
         AND NOT EXISTS ( \
           SELECT 1 FROM asset_bindings b \
           WHERE b.tenant_id = a.tenant_id AND b.asset_id = a.id AND b.revoked_at IS NULL) \
         AND NOT EXISTS ( \
           SELECT 1 FROM prism_version_assets p \
           WHERE p.tenant_id = a.tenant_id AND p.asset_id = a.id) \
       LIMIT $1)",
    "DELETE FROM chat_attachments WHERE (tenant_id, id) IN ( \
       SELECT tenant_id, id FROM chat_attachments WHERE expires_at < now() LIMIT $1)",
    // A file can be sent in a second chat by id, and then it lives as long as the last of them. A
    // turn that is still running has no message yet and reserves its files instead. The outer
    // condition is the one that counts: PostgreSQL checks it again on a row that a turn reserved
    // after this statement had looked, and it does not run the subquery again.
    "DELETE FROM chat_attachments \
     WHERE (reserved_until IS NULL OR reserved_until <= now()) AND (tenant_id, id) IN ( \
       SELECT f.tenant_id, f.id FROM chat_attachments f \
       JOIN chat_sessions s ON s.tenant_id = f.tenant_id AND s.id = f.chat_id \
       WHERE s.deleted_at IS NOT NULL \
         AND (f.reserved_until IS NULL OR f.reserved_until <= now()) AND NOT EXISTS ( \
         SELECT 1 FROM chat_sessions o \
         JOIN chat_messages m ON m.tenant_id = o.tenant_id AND m.session_id = o.id \
         WHERE o.tenant_id = f.tenant_id AND o.user_id = f.user_id AND o.deleted_at IS NULL \
           AND m.attachments @> jsonb_build_array(jsonb_build_object('id', f.id))) \
       LIMIT $1)",
    "DELETE FROM project_files WHERE (tenant_id, id) IN ( \
       SELECT f.tenant_id, f.id FROM project_files f \
       JOIN projects p ON p.tenant_id = f.tenant_id AND p.id = f.project_id \
       WHERE p.deleted_at IS NOT NULL LIMIT $1)",
    "DELETE FROM avatar_images WHERE (tenant_id, id) IN ( \
       SELECT i.tenant_id, i.id FROM avatar_images i \
       JOIN agents a ON a.tenant_id = i.tenant_id AND a.id = i.agent_id \
       WHERE a.deleted_at IS NOT NULL LIMIT $1)",
];

/// What one sweep did with the queued keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ObjectReport {
    pub deleted: u64,
    /// Still named by a live row; that row's own deletion queues the key again.
    pub kept: u64,
    pub failed: u64,
    /// Queued for another store than this one, which is the only one that can finish them.
    pub elsewhere: u64,
}

/// Queues an object that no row ever named, for example after a failed upload. A key whose row is
/// deleted needs no call: the row's trigger queues it.
///
/// # Errors
/// Returns a database error on failure.
pub async fn enqueue_object_deletion(
    tx: &mut TenantTx<'_>,
    object_key: &str,
) -> Result<(), WorkerError> {
    let tenant_id = tx.tenant_id().as_uuid();
    sqlx::query("INSERT INTO object_deletions (tenant_id, object_key) VALUES ($1, $2)")
        .bind(tenant_id)
        .bind(object_key)
        .execute(tx.conn())
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

/// Deletes the file rows of every tenant that nobody can reach any more; returns how many.
///
/// One tenant's failure is logged and does not stop the others.
///
/// # Errors
/// Returns a database error when the tenants cannot be listed.
#[instrument(skip_all)]
pub async fn purge_rows(pool: &DbPool) -> Result<u64, WorkerError> {
    let tenants: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM tenants")
        .fetch_all(pool.raw_pool())
        .await?;
    let mut purged = 0;
    for tenant in tenants {
        match purge_tenant_rows(pool, TenantId::from_uuid(tenant)).await {
            Ok(rows) => purged += rows,
            Err(error) => {
                tracing::error!(tenant_id = %tenant, error = %error, "file row sweep failed for a tenant");
            }
        }
    }
    Ok(purged)
}

/// [`purge_rows`] for one tenant.
///
/// # Errors
/// Returns a database error on failure.
pub async fn purge_tenant_rows(pool: &DbPool, tenant: TenantId) -> Result<u64, WorkerError> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    if on_legal_hold(&mut tx).await? {
        return Ok(0);
    }
    let mut purged = 0;
    for statement in PURGE_STATEMENTS {
        purged += sqlx::query(statement)
            .bind(PURGE_LIMIT)
            .execute(tx.conn())
            .await?
            .rows_affected();
    }
    tx.commit().await?;
    Ok(purged)
}

pub(crate) async fn on_legal_hold(tx: &mut TenantTx<'_>) -> Result<bool, WorkerError> {
    let tenant_id = tx.tenant_id().as_uuid();
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tenant_retention_policies WHERE tenant_id = $1 AND legal_hold)",
    )
    .bind(tenant_id)
    .fetch_one(tx.conn())
    .await?)
}

// ---------------------------------------------------------------------------
// Objects
// ---------------------------------------------------------------------------

/// Deletes the objects of every key that is due and was queued for `store`, including those of
/// tenants that no longer exist. Safe to run from several workers at once.
///
/// # Errors
/// Returns [`WorkerError::WrongStore`] or another store error, with nothing claimed, unless `store`
/// is the one the API server registered or still has keys from the time it was; or a database error
/// when the queue cannot be read.
#[instrument(skip_all)]
pub async fn delete_objects(
    pool: &DbPool,
    store: &ObjectStore,
) -> Result<ObjectReport, WorkerError> {
    let registered = registered_store_id(pool.raw_pool())
        .await?
        .ok_or(WorkerError::StoreNotRegistered)?;
    let store_id = carried_store_id(store)
        .await?
        .ok_or(WorkerError::WrongStore)?;
    // A key queued by a transaction that was open while the first store was registered has no store
    // yet. It can only be the first one's, whichever store this is.
    sqlx::query("SELECT adopt_late_object_deletions()")
        .execute(pool.raw_pool())
        .await?;
    let (own, elsewhere): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE store_id = $1), \
                count(*) FILTER (WHERE store_id IS DISTINCT FROM $1) FROM object_deletions",
    )
    .bind(store_id)
    .fetch_one(pool.raw_pool())
    .await?;
    if store_id != registered && own == 0 {
        return Err(WorkerError::WrongStore);
    }
    if elsewhere > 0 {
        tracing::error!(
            keys = elsewhere,
            "stored files wait to be deleted from another object store than this worker uses"
        );
    }
    let tenants: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT tenant_id FROM object_deletions \
         WHERE next_attempt_at <= now() AND store_id = $1",
    )
    .bind(store_id)
    .fetch_all(pool.raw_pool())
    .await?;
    let mut total = ObjectReport {
        elsewhere: u64::try_from(elsewhere).unwrap_or(0),
        ..ObjectReport::default()
    };
    for tenant in tenants {
        match delete_tenant_objects(pool, store, store_id, TenantId::from_uuid(tenant)).await {
            Ok(report) => {
                total.deleted += report.deleted;
                total.kept += report.kept;
                total.failed += report.failed;
            }
            Err(error) => {
                tracing::error!(tenant_id = %tenant, error = %error, "stored file sweep failed for a tenant");
            }
        }
    }
    Ok(total)
}

/// [`delete_objects`] for one tenant. `store_id` is the id that `store` carries.
///
/// # Errors
/// Returns a database error on failure. A store error is recorded on its row and retried later.
pub async fn delete_tenant_objects(
    pool: &DbPool,
    store: &ObjectStore,
    store_id: Uuid,
    tenant: TenantId,
) -> Result<ObjectReport, WorkerError> {
    let mut report = ObjectReport::default();
    loop {
        let (due, kept) = claim(pool, store_id, tenant).await?;
        report.kept += kept;
        if due.is_empty() && kept == 0 {
            return Ok(report);
        }
        for deletion in due {
            match delete_one(store, tenant, &deletion.object_key).await {
                Ok(()) => {
                    settle_deleted(pool, tenant, &deletion).await?;
                    report.deleted += 1;
                }
                Err(code) => {
                    tracing::warn!(
                        tenant_id = %tenant,
                        deletion_id = %deletion.id,
                        attempts = deletion.attempts,
                        error = code,
                        "stored file was not deleted; it will be retried"
                    );
                    settle_failed(pool, tenant, &deletion, code).await?;
                    report.failed += 1;
                }
            }
        }
    }
}

#[derive(sqlx::FromRow)]
struct ClaimedDeletion {
    id: Uuid,
    object_key: String,
    attempts: i32,
}

/// Leases a batch of due keys and drops those a live row still points at. Returns the keys to delete
/// and how many were dropped.
async fn claim(
    pool: &DbPool,
    store_id: Uuid,
    tenant: TenantId,
) -> Result<(Vec<ClaimedDeletion>, u64), WorkerError> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    if on_legal_hold(&mut tx).await? {
        return Ok((Vec::new(), 0));
    }
    let mut claimed: Vec<ClaimedDeletion> = sqlx::query_as(
        "UPDATE object_deletions \
         SET attempts = attempts + 1, updated_at = now(), \
             next_attempt_at = now() + make_interval(secs => $3) \
         WHERE tenant_id = $1 AND id IN ( \
           SELECT id FROM object_deletions \
           WHERE tenant_id = $1 AND next_attempt_at <= now() AND store_id = $4 \
           ORDER BY next_attempt_at, id LIMIT $2 FOR UPDATE SKIP LOCKED) \
         RETURNING id, object_key, attempts",
    )
    .bind(tenant.as_uuid())
    .bind(CLAIM_LIMIT)
    .bind(LEASE_SECS)
    .bind(store_id)
    .fetch_all(tx.conn())
    .await?;
    let keys: Vec<&str> = claimed.iter().map(|c| c.object_key.as_str()).collect();
    let live: Vec<String> = sqlx::query_scalar(
        "SELECT object_key FROM avatar_images WHERE tenant_id = $1 AND object_key = ANY($2) \
         UNION \
         SELECT object_key FROM project_files WHERE tenant_id = $1 AND object_key = ANY($2) \
         UNION \
         SELECT object_key FROM asset_renditions WHERE tenant_id = $1 AND object_key = ANY($2) \
         UNION \
         SELECT object_key FROM chat_attachments WHERE tenant_id = $1 AND object_key = ANY($2) \
         UNION \
         SELECT p.object_key FROM chat_attachments f, \
                jsonb_array_elements_text(f.visual_page_keys) AS p(object_key) \
         WHERE f.tenant_id = $1 AND f.visual_page_keys ?| $2 AND p.object_key = ANY($2)",
    )
    .bind(tenant.as_uuid())
    .bind(&keys)
    .fetch_all(tx.conn())
    .await?;
    let kept = claimed
        .extract_if(.., |c| live.contains(&c.object_key))
        .map(|c| c.id)
        .collect::<Vec<_>>();
    let dropped = sqlx::query("DELETE FROM object_deletions WHERE tenant_id = $1 AND id = ANY($2)")
        .bind(tenant.as_uuid())
        .bind(&kept)
        .execute(tx.conn())
        .await?
        .rows_affected();
    tx.commit().await?;
    Ok((claimed, dropped))
}

/// Returns the code to record when the object may still be there.
async fn delete_one(store: &ObjectStore, tenant: TenantId, key: &str) -> Result<(), &'static str> {
    // The live check sees only this tenant's rows, so a key outside its prefix could be another
    // tenant's file.
    if !key.starts_with(&format!("tenants/{tenant}/")) {
        return Err("key_outside_tenant");
    }
    store.delete(key).await.map_err(|err| err.code.as_str())
}

async fn settle_deleted(
    pool: &DbPool,
    tenant: TenantId,
    deletion: &ClaimedDeletion,
) -> Result<(), WorkerError> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    sqlx::query("DELETE FROM object_deletions WHERE tenant_id = $1 AND id = $2")
        .bind(tenant.as_uuid())
        .bind(deletion.id)
        .execute(tx.conn())
        .await?;
    Ok(tx.commit().await?)
}

/// Retries after 1, 2, 4… minutes, and every 6 hours at most: a store can be down for a weekend, and
/// the file still has to go.
async fn settle_failed(
    pool: &DbPool,
    tenant: TenantId,
    deletion: &ClaimedDeletion,
    code: &str,
) -> Result<(), WorkerError> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    // Fenced on `attempts`: a worker that overran its lease must not cut short the next one's.
    sqlx::query(
        "UPDATE object_deletions \
         SET last_error = $4, updated_at = now(), \
             next_attempt_at = now() + \
               LEAST(interval '1 minute' * 2 ^ LEAST(attempts - 1, 20), interval '6 hours') \
         WHERE tenant_id = $1 AND id = $2 AND attempts = $3",
    )
    .bind(tenant.as_uuid())
    .bind(deletion.id)
    .bind(deletion.attempts)
    .bind(code)
    .execute(tx.conn())
    .await?;
    Ok(tx.commit().await?)
}

// ---------------------------------------------------------------------------
// Store identity
// ---------------------------------------------------------------------------

async fn registered_store_id<'e>(
    db: impl sqlx::PgExecutor<'e>,
) -> Result<Option<Uuid>, WorkerError> {
    Ok(
        sqlx::query_scalar("SELECT store_id FROM object_store_identities")
            .fetch_optional(db)
            .await?,
    )
}

/// The id a store carries, or `None` for a store no server has registered.
async fn carried_store_id(store: &ObjectStore) -> Result<Option<Uuid>, WorkerError> {
    match store.get(STORE_ID_KEY).await {
        Ok(bytes) => Ok(Uuid::try_parse_ascii(&bytes).ok()),
        Err(err) if err.code == ErrorCode::NotFound => Ok(None),
        Err(err) => Err(WorkerError::StoreUnreadable(err.code.as_str())),
    }
}

/// Marks `store` as the one the API server writes to. Called by the server at startup; does nothing
/// when the store already carries the registered id.
///
/// An id that the store already carries is kept, also when another one is registered: the keys
/// queued for it are known by that id. Only a store without one gets a new id. Either way, the store
/// used before is no longer the registered one.
///
/// Servers that start together take turns: each would otherwise see a store without an id and give it
/// one, and the keys queued for the id that was overwritten could never be finished.
///
/// # Errors
/// Returns a store or database error, also when another server takes its time; the caller retries.
pub async fn register_store(pool: &DbPool, store: &ObjectStore) -> Result<(), WorkerError> {
    loop {
        let mut tx = pool.raw_pool().begin().await?;
        // Ends with the transaction, so a server that dies lets go of it.
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(REGISTER_LOCK)
            .execute(&mut *tx)
            .await?;
        let registered = registered_store_id(&mut *tx).await?;
        let marked = tokio::time::timeout(MARK_TIMEOUT, mark_store(store, registered));
        let Some(store_id) = marked
            .await
            .map_err(|_| WorkerError::StoreUnreadable("timeout"))??
        else {
            return Ok(());
        };
        // A server of an older version does not take the lock. Compare and swap: the one that loses
        // goes round again and sees, or repairs, what the other wrote.
        let swapped = sqlx::query(
            "INSERT INTO object_store_identities AS i (store_id) VALUES ($1) \
             ON CONFLICT (is_current) DO UPDATE SET store_id = $1, updated_at = now() \
             WHERE i.store_id IS NOT DISTINCT FROM $2",
        )
        .bind(store_id)
        .bind(registered)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        if swapped == 1 {
            return Ok(());
        }
    }
}

/// Makes sure that `store` carries an id. Returns it, or `None` when it is the `registered` one.
async fn mark_store(
    store: &ObjectStore,
    registered: Option<Uuid>,
) -> Result<Option<Uuid>, WorkerError> {
    if let Some(id) = carried_store_id(store).await? {
        return Ok((registered != Some(id)).then_some(id));
    }
    let id = Uuid::now_v7();
    store
        .put(STORE_ID_KEY, id.to_string().as_bytes(), "text/plain")
        .await
        .map_err(|err| WorkerError::StoreUnreadable(err.code.as_str()))?;
    Ok(Some(id))
}
