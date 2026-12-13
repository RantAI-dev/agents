//! A person's file that should be gone is gone: its row, and its bytes in an S3 store.
//!
//! The store is a loopback S3 stub, so these tests exercise the worker's real client and can make the
//! store fail. Keys and rows live in the shared test database, where another test's sweep could take
//! them, so every test here holds one advisory lock.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_storage::{ObjectStore, S3Config};
use agents_worker::WorkerError;
use agents_worker::files::{
    ObjectReport, delete_objects, delete_tenant_objects, enqueue_object_deletion, purge_rows,
    purge_tenant_rows, register_store,
};
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::{BoxError, seed_tenant, test_urls};

type TestResult<T = ()> = Result<T, BoxError>;

/// Shared with `it_chat_attachments.rs` in `agents-server`.
const QUEUE_LOCK: i64 = 4_800_048;

// ---------------------------------------------------------------------------
// Store stub
// ---------------------------------------------------------------------------

/// Counts the requests that wait, and those that may go on.
struct Gate {
    asked: Semaphore,
    go: Semaphore,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            asked: Semaphore::new(0),
            go: Semaphore::new(0),
        }
    }
}

#[derive(Default)]
struct Objects {
    stored: BTreeMap<String, Vec<u8>>,
    deletes: Vec<String>,
    failing: bool,
    /// The next request with this method for this key waits for [`Store::release`].
    hold: Option<(Method, &'static str)>,
    gate: Arc<Gate>,
}

#[derive(Clone)]
struct Store {
    client: ObjectStore,
    objects: Arc<Mutex<Objects>>,
}

impl Store {
    async fn start() -> TestResult<Self> {
        let objects = Arc::new(Mutex::new(Objects::default()));
        let app = Router::new()
            .fallback(Self::answer)
            .with_state(Arc::clone(&objects));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client = ObjectStore::s3(S3Config {
            endpoint,
            bucket: "bucket".to_owned(),
            region: "us-east-1".to_owned(),
            access_key: "key".to_owned(),
            secret_key: "secret".to_owned(),
        })?;
        Ok(Self { client, objects })
    }

    async fn answer(
        State(objects): State<Arc<Mutex<Objects>>>,
        method: Method,
        uri: Uri,
        body: Bytes,
    ) -> Response {
        let Some(key) = uri.path().strip_prefix("/bucket/").map(str::to_owned) else {
            return StatusCode::OK.into_response();
        };
        let gate = {
            let mut objects = objects.lock().unwrap_or_else(PoisonError::into_inner);
            let is_held = objects.hold.as_ref() == Some(&(method.clone(), &*key));
            is_held.then(|| {
                objects.hold = None;
                Arc::clone(&objects.gate)
            })
        };
        if let Some(gate) = gate {
            gate.asked.add_permits(1);
            if let Ok(permit) = gate.go.acquire().await {
                permit.forget();
            }
        }
        let mut objects = objects.lock().unwrap_or_else(PoisonError::into_inner);
        if objects.failing {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        match method {
            Method::PUT => {
                objects.stored.insert(key, body.to_vec());
                StatusCode::OK.into_response()
            }
            Method::DELETE => {
                objects.stored.remove(&key);
                objects.deletes.push(key);
                StatusCode::NO_CONTENT.into_response()
            }
            _ => objects.stored.get(&key).map_or_else(
                || StatusCode::NOT_FOUND.into_response(),
                |bytes| bytes.clone().into_response(),
            ),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Objects> {
        self.objects.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The id it carries since it was registered.
    fn id(&self) -> TestResult<Uuid> {
        let objects = self.lock();
        let id = objects.stored.get("system/store-id").ok_or("no id")?;
        Ok(Uuid::try_parse_ascii(id)?)
    }

    fn fail(&self, failing: bool) {
        self.lock().failing = failing;
    }

    fn hold(&self, method: Method, key: &'static str) {
        self.lock().hold = Some((method, key));
    }

    /// Resolves once the held request has arrived.
    async fn held(&self) -> TestResult {
        let gate = Arc::clone(&self.lock().gate);
        let permit = tokio::time::timeout(Duration::from_secs(10), gate.asked.acquire());
        permit.await??.forget();
        Ok(())
    }

    fn release(&self) {
        self.lock().gate.go.add_permits(1);
    }

    fn has(&self, key: &str) -> bool {
        self.lock().stored.contains_key(key)
    }

    /// How often each of this tenant's objects was deleted.
    fn deletes(&self, tenant: TenantId) -> BTreeMap<String, usize> {
        let prefix = format!("tenants/{tenant}/");
        let mut counts = BTreeMap::new();
        for key in &self.lock().deletes {
            if key.starts_with(&prefix) {
                *counts.entry(key.clone()).or_default() += 1;
            }
        }
        counts
    }
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

struct Fx {
    migrator: DbPool,
    app: DbPool,
    maint: DbPool,
    store: Store,
    tenant: TenantId,
    user: UserId,
    /// Holds [`QUEUE_LOCK`] until the test ends.
    _lock: sqlx::Transaction<'static, sqlx::Postgres>,
}

#[derive(Default)]
struct Attachment {
    chat: Option<Uuid>,
    /// Hours from now.
    expires_in: Option<i32>,
    pages: Vec<String>,
}

impl Fx {
    async fn new() -> TestResult<Option<Self>> {
        let Some((migrator_url, app_url, maint_url)) = test_urls()? else {
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let mut lock = migrator.raw_pool().begin().await?;
        sqlx::raw_sql("SET LOCAL lock_timeout = 0")
            .execute(&mut *lock)
            .await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(QUEUE_LOCK)
            .execute(&mut *lock)
            .await?;
        let app = DbPool::connect(&app_url, 4).await?;
        let (tenant, user) = (TenantId::new(), UserId::new());
        seed_tenant(&app, tenant, user, "files").await?;
        let store = Store::start().await?;
        register_store(&app, &store.client).await?;
        Ok(Some(Self {
            migrator,
            app,
            maint: DbPool::connect(&maint_url, 6).await?,
            store,
            tenant,
            user,
            _lock: lock,
        }))
    }

    async fn second_tenant(&self) -> TestResult<(TenantId, UserId)> {
        let (tenant, user) = (TenantId::new(), UserId::new());
        seed_tenant(&self.app, tenant, user, "files-other").await?;
        Ok((tenant, user))
    }

    fn key(&self, name: &str) -> String {
        format!("tenants/{}/files/{name}", self.tenant)
    }

    /// Runs one statement as the API role inside the tenant, with `$1` the tenant and `$2` the user.
    async fn run(&self, sql: &str) -> TestResult<u64> {
        self.run_as(self.tenant, self.user, sql).await
    }

    async fn run_as(&self, tenant: TenantId, user: UserId, sql: &str) -> TestResult<u64> {
        Self::run_on(&self.app, tenant, user, sql).await
    }

    async fn run_on(pool: &DbPool, tenant: TenantId, user: UserId, sql: &str) -> TestResult<u64> {
        let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
        let rows = sqlx::query(sql)
            .bind(tenant.as_uuid())
            .bind(user.as_uuid())
            .execute(tx.conn())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(rows)
    }

    async fn store_object(&self, key: &str) -> TestResult {
        self.store
            .client
            .put(key, b"bytes", "text/plain")
            .await
            .map_err(|err| err.code.as_str())?;
        Ok(())
    }

    async fn attach(&self, key: &str, attachment: &Attachment) -> TestResult<Uuid> {
        self.attach_as(self.tenant, self.user, key, attachment)
            .await
    }

    async fn attach_as(
        &self,
        tenant: TenantId,
        user: UserId,
        key: &str,
        attachment: &Attachment,
    ) -> TestResult<Uuid> {
        let id = Uuid::now_v7();
        for object in attachment.pages.iter().map(String::as_str).chain([key]) {
            self.store_object(object).await?;
        }
        let mut tx = self.app.begin_tenant(tenant, Some(user)).await?;
        sqlx::query(
            "INSERT INTO chat_attachments \
               (id, tenant_id, user_id, chat_id, filename, mime_type, kind, byte_size, sha256, \
                object_key, visual_page_keys, expires_at) \
             VALUES ($1, $2, $3, $4, 'f', 'text/plain', 'text', 5, '', $5, $6, \
                     now() + make_interval(hours => $7))",
        )
        .bind(id)
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .bind(attachment.chat)
        .bind(key)
        .bind(json!(attachment.pages))
        .bind(attachment.expires_in)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn chat(&self) -> TestResult<Uuid> {
        let id = Uuid::now_v7();
        self.run(&format!(
            "INSERT INTO chat_sessions (id, tenant_id, user_id) VALUES ('{id}', $1, $2)"
        ))
        .await?;
        Ok(id)
    }

    async fn project_with_file(&self, name: &str) -> TestResult<(Uuid, String)> {
        let (id, file, key) = (Uuid::now_v7(), Uuid::now_v7(), self.key(name));
        self.store_object(&key).await?;
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "INSERT INTO projects (id, tenant_id, owner_user_id, name) VALUES ($1, $2, $3, 'p')",
        )
        .bind(id)
        .bind(self.tenant.as_uuid())
        .bind(self.user.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO project_files \
               (id, tenant_id, project_id, filename, content_type, size_bytes, object_key) \
             VALUES ($1, $2, $3, 'f', 'text/plain', 5, $4)",
        )
        .bind(file)
        .bind(self.tenant.as_uuid())
        .bind(id)
        .bind(&key)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok((id, key))
    }

    async fn agent_with_photo(&self) -> TestResult<(Uuid, String)> {
        let id = Uuid::now_v7();
        self.run(&format!(
            "INSERT INTO agents (id, tenant_id, owner_user_id, name) VALUES ('{id}', $1, $2, 'a')"
        ))
        .await?;
        Ok((id, self.photo("agent_id", id).await?))
    }

    async fn member_with_photo(&self) -> TestResult<String> {
        self.run(&format!(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id) VALUES ('{}', $1, $2)",
            Uuid::now_v7()
        ))
        .await?;
        self.photo("user_id", self.user.as_uuid()).await
    }

    async fn photo(&self, subject: &str, subject_id: Uuid) -> TestResult<String> {
        let id = Uuid::now_v7();
        let key = format!("tenants/{}/avatars/{id}", self.tenant);
        self.store_object(&key).await?;
        let mut tx = self.app.begin_tenant(self.tenant, None).await?;
        sqlx::query(&format!(
            "INSERT INTO avatar_images (id, tenant_id, {subject}, mime_type, byte_size, object_key) \
             VALUES ($1, $2, $3, 'image/png', 5, $4)"
        ))
        .bind(id)
        .bind(self.tenant.as_uuid())
        .bind(subject_id)
        .bind(&key)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(key)
    }

    async fn queued(&self) -> TestResult<BTreeSet<String>> {
        let keys: Vec<String> =
            sqlx::query_scalar("SELECT object_key FROM object_deletions WHERE tenant_id = $1")
                .bind(self.tenant.as_uuid())
                .fetch_all(self.maint.raw_pool())
                .await?;
        Ok(keys.into_iter().collect())
    }

    async fn purge(&self) -> TestResult<u64> {
        Ok(purge_tenant_rows(&self.maint, self.tenant).await?)
    }

    async fn delete(&self) -> TestResult<ObjectReport> {
        let store = &self.store.client;
        Ok(delete_tenant_objects(&self.maint, store, self.store.id()?, self.tenant).await?)
    }

    /// As on a new installation: no server has registered a store.
    async fn forget_the_store(&self) -> TestResult {
        sqlx::query("DELETE FROM object_store_identities")
            .execute(self.migrator.raw_pool())
            .await?;
        Ok(())
    }

    async fn hold(&self, on: bool) -> TestResult {
        self.run(&format!(
            "INSERT INTO tenant_retention_policies (tenant_id, legal_hold) \
             SELECT $1, {on} WHERE $2::uuid IS NOT NULL \
             ON CONFLICT (tenant_id) DO UPDATE SET legal_hold = {on}"
        ))
        .await?;
        Ok(())
    }
}

fn deleted(count: u64) -> ObjectReport {
    ObjectReport {
        deleted: count,
        ..ObjectReport::default()
    }
}

fn set<const N: usize>(keys: [&String; N]) -> BTreeSet<String> {
    keys.into_iter().cloned().collect()
}

// ---------------------------------------------------------------------------
// Rows that nobody can reach
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_expired_upload_goes_with_its_pages_and_a_live_one_stays() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let [old, old_page, live, live_page, forever] =
        ["old", "old-page", "live", "live-page", "forever"].map(|name| fx.key(name));
    let expiring = |hours, page: &String| Attachment {
        expires_in: Some(hours),
        pages: vec![page.clone()],
        ..Attachment::default()
    };
    fx.attach(&old, &expiring(-1, &old_page)).await?;
    fx.attach(&live, &expiring(1, &live_page)).await?;
    fx.attach(&forever, &Attachment::default()).await?;
    let (other, other_user) = fx.second_tenant().await?;
    let other_key = format!("tenants/{other}/files/old");
    fx.attach_as(other, other_user, &other_key, &expiring(-1, &other_key))
        .await?;

    assert_eq!(fx.purge().await?, 1);
    assert_eq!(fx.queued().await?, set([&old, &old_page]));
    assert_eq!(fx.delete().await?, deleted(2));

    for (key, kept) in [
        (&old, false),
        (&old_page, false),
        (&live, true),
        (&live_page, true),
        (&forever, true),
        (&other_key, true),
    ] {
        assert_eq!(fx.store.has(key), kept, "{key}");
    }
    assert!(fx.queued().await?.is_empty(), "the queue is empty again");
    let other_rows = fx
        .run_as(
            other,
            other_user,
            "SELECT 1 FROM chat_attachments WHERE tenant_id = $1 AND user_id = $2",
        )
        .await?;
    assert_eq!(other_rows, 1, "another tenant's row is untouched");
    Ok(())
}

#[tokio::test]
async fn files_of_deleted_things_go_and_files_of_the_rest_stay() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let in_chat = |chat| Attachment {
        chat: Some(chat),
        ..Attachment::default()
    };
    let (gone_chat, kept_chat) = (fx.chat().await?, fx.chat().await?);
    let [gone_file, resent_file, kept_file] = ["gone", "resent", "kept"].map(|name| fx.key(name));
    fx.attach(&gone_file, &in_chat(gone_chat)).await?;
    let resent = fx.attach(&resent_file, &in_chat(gone_chat)).await?;
    fx.attach(&kept_file, &in_chat(kept_chat)).await?;
    fx.run(&format!(
        "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content, attachments) \
         SELECT '{}', $1, '{kept_chat}', 1, 'user', '\"hi\"', '[{{\"id\": \"{resent}\"}}]' \
         WHERE $2::uuid IS NOT NULL",
        Uuid::now_v7()
    ))
    .await?;
    let (gone_project, gone_project_file) = fx.project_with_file("gone-project").await?;
    let (_, kept_project_file) = fx.project_with_file("kept-project").await?;
    let (gone_agent, gone_photo) = fx.agent_with_photo().await?;
    let (_, kept_photo) = fx.agent_with_photo().await?;
    let member_photo = fx.member_with_photo().await?;

    assert_eq!(fx.purge().await?, 0, "nothing is deleted yet");
    for (table, id) in [
        ("chat_sessions", gone_chat),
        ("projects", gone_project),
        ("agents", gone_agent),
    ] {
        let sql = format!(
            "UPDATE {table} SET deleted_at = now() \
             WHERE id = '{id}' AND tenant_id = $1 AND $2::uuid IS NOT NULL"
        );
        assert_eq!(fx.run(&sql).await?, 1);
    }
    // Reversible, unlike the three above.
    fx.run(
        "UPDATE tenant_memberships SET status = 'suspended' WHERE tenant_id = $1 AND user_id = $2",
    )
    .await?;

    assert_eq!(fx.purge().await?, 3);
    assert_eq!(fx.delete().await?, deleted(3));
    for (key, kept) in [
        (&gone_file, false),
        (&gone_project_file, false),
        (&gone_photo, false),
        (&resent_file, true),
        (&kept_file, true),
        (&kept_project_file, true),
        (&kept_photo, true),
        (&member_photo, true),
    ] {
        assert_eq!(fx.store.has(key), kept, "{key}");
    }

    fx.run("UPDATE chat_sessions SET deleted_at = now() WHERE tenant_id = $1 AND user_id = $2")
        .await?;
    assert_eq!(fx.purge().await?, 2, "the last chat is deleted too");
    assert_eq!(fx.delete().await?, deleted(2));
    assert!(!fx.store.has(&resent_file));
    Ok(())
}

#[tokio::test]
async fn a_legal_hold_keeps_rows_and_objects_until_it_ends() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let [expired, removed] = ["expired", "removed"].map(|name| fx.key(name));
    let removed_id = fx.attach(&removed, &Attachment::default()).await?;
    let attachment = Attachment {
        expires_in: Some(-1),
        ..Attachment::default()
    };
    fx.attach(&expired, &attachment).await?;
    fx.run(&format!(
        "DELETE FROM chat_attachments WHERE id = '{removed_id}' AND tenant_id = $1 AND user_id = $2"
    ))
    .await?;

    fx.hold(true).await?;
    assert_eq!(fx.purge().await?, 0);
    assert_eq!(fx.delete().await?, ObjectReport::default());
    assert!(fx.store.has(&expired) && fx.store.has(&removed));
    assert_eq!(fx.queued().await?, set([&removed]));

    fx.hold(false).await?;
    assert_eq!(fx.purge().await?, 1);
    assert_eq!(fx.delete().await?, deleted(2));
    assert!(!fx.store.has(&expired) && !fx.store.has(&removed));
    Ok(())
}

// ---------------------------------------------------------------------------
// What queues a key
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cascades_and_replaced_keys_queue_their_objects() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (project, project_file) = fx.project_with_file("project").await?;
    let (agent, agent_photo) = fx.agent_with_photo().await?;
    let member_photo = fx.member_with_photo().await?;
    let [file, page_1, page_2, new_file] =
        ["file", "page-1", "page-2", "new-file"].map(|name| fx.key(name));
    let attachment = Attachment {
        pages: vec![page_1.clone(), page_2.clone()],
        ..Attachment::default()
    };
    fx.attach(&file, &attachment).await?;

    fx.run("UPDATE chat_attachments SET filename = 'g', object_key = object_key WHERE tenant_id = $1 AND user_id = $2")
        .await?;
    assert!(
        fx.queued().await?.is_empty(),
        "an update that keeps the keys queues nothing"
    );
    fx.run(&format!(
        "UPDATE chat_attachments SET object_key = '{new_file}', visual_page_keys = '[\"{page_2}\"]' \
         WHERE tenant_id = $1 AND user_id = $2"
    ))
    .await?;
    assert_eq!(
        fx.queued().await?,
        set([&file, &page_1]),
        "only the keys that are no longer named"
    );

    for parent in [
        format!(
            "DELETE FROM projects WHERE id = '{project}' AND tenant_id = $1 AND $2::uuid IS NOT NULL"
        ),
        format!(
            "DELETE FROM agents WHERE id = '{agent}' AND tenant_id = $1 AND owner_user_id = $2"
        ),
        "DELETE FROM tenant_memberships WHERE tenant_id = $1 AND user_id = $2".to_owned(),
    ] {
        assert_eq!(fx.run(&parent).await?, 1);
    }
    assert_eq!(
        fx.queued().await?,
        set([&file, &page_1, &project_file, &agent_photo, &member_photo])
    );

    let (_, replaced) = fx.project_with_file("replaced").await?;
    let sql = format!(
        "UPDATE project_files SET object_key = '{}' WHERE tenant_id = $1 AND $2::uuid IS NOT NULL",
        fx.key("replacement")
    );
    assert_eq!(fx.run(&sql).await?, 1);
    assert!(fx.queued().await?.contains(&replaced));

    // The API role may not update a photo row, so only an operator's SQL can replace its key,
    // and a table check ties the key to the row's id.
    let (agent, old_photo) = fx.agent_with_photo().await?;
    let photo = Uuid::now_v7();
    let sql = format!(
        "UPDATE avatar_images SET id = '{photo}', object_key = 'tenants/{}/avatars/{photo}' \
         WHERE agent_id = '{agent}' AND tenant_id = $1 AND $2::uuid IS NOT NULL",
        fx.tenant
    );
    assert_eq!(Fx::run_on(&fx.migrator, fx.tenant, fx.user, &sql).await?, 1);
    assert!(fx.queued().await?.contains(&old_photo));

    assert_eq!(fx.delete().await?, deleted(7));
    assert!(fx.store.has(&page_2));
    Ok(())
}

#[tokio::test]
async fn a_rolled_back_delete_queues_nothing() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    fx.attach(&fx.key("kept"), &Attachment::default()).await?;
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
    sqlx::query("DELETE FROM chat_attachments WHERE tenant_id = $1")
        .bind(fx.tenant.as_uuid())
        .execute(tx.conn())
        .await?;
    tx.rollback().await?;
    assert!(fx.queued().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_queue_is_closed_to_other_tenants() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (other, _) = fx.second_tenant().await?;
    let mut tx = fx.app.begin_tenant(fx.tenant, None).await?;
    enqueue_object_deletion(&mut tx, &fx.key("own")).await?;
    tx.commit().await?;
    assert_eq!(fx.queued().await?, set([&fx.key("own")]));

    let insert_into = |context: TenantId, tenant: TenantId| {
        let app = fx.app.clone();
        async move {
            let mut tx = app.begin_tenant(context, None).await?;
            sqlx::query("INSERT INTO object_deletions (tenant_id, object_key) VALUES ($1, 'x')")
                .bind(tenant.as_uuid())
                .execute(tx.conn())
                .await?;
            Ok::<_, BoxError>(())
        }
    };
    assert!(insert_into(fx.tenant, fx.tenant).await.is_ok());
    assert!(insert_into(other, fx.tenant).await.is_err());

    let read = fx
        .run(
            "SELECT object_key FROM object_deletions WHERE tenant_id = $1 AND $2::uuid IS NOT NULL",
        )
        .await;
    assert!(
        read.is_err(),
        "the API role may add keys and never read them"
    );
    for (context, changed) in [(other, 0), (fx.tenant, 1)] {
        let mut tx = fx.maint.begin_tenant(context, None).await?;
        let rows = sqlx::query("DELETE FROM object_deletions WHERE tenant_id = $1")
            .bind(fx.tenant.as_uuid())
            .execute(tx.conn())
            .await?
            .rows_affected();
        assert_eq!(rows, changed);
        tx.commit().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Deleting the objects
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_storage_failure_keeps_the_key_for_a_later_sweep() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let key = fx.key("stubborn");
    fx.attach(&key, &Attachment::default()).await?;
    fx.run("DELETE FROM chat_attachments WHERE tenant_id = $1 AND user_id = $2")
        .await?;

    fx.store.fail(true);
    let report = fx.delete().await?;
    assert_eq!((report.deleted, report.failed), (0, 1));
    let (attempts, error, waits): (i32, String, bool) = sqlx::query_as(
        "SELECT attempts, last_error, \
                next_attempt_at BETWEEN now() + interval '30 seconds' AND now() + interval '1 minute' \
         FROM object_deletions WHERE tenant_id = $1",
    )
    .bind(fx.tenant.as_uuid())
    .fetch_one(fx.maint.raw_pool())
    .await?;
    assert_eq!((attempts, error.as_str(), waits), (1, "internal", true));

    fx.store.fail(false);
    assert_eq!(fx.delete().await?, ObjectReport::default(), "not due yet");
    assert!(fx.store.has(&key));

    let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
    sqlx::query("UPDATE object_deletions SET next_attempt_at = now() WHERE tenant_id = $1")
        .bind(fx.tenant.as_uuid())
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    assert_eq!(fx.delete().await?, deleted(1));
    assert!(!fx.store.has(&key));
    assert!(fx.queued().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn sweepers_at_once_delete_each_object_once_and_lose_none() -> TestResult {
    const FILES: usize = 250;
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let keys: Vec<String> = (0..FILES).map(|n| fx.key(&format!("f{n}"))).collect();
    let mut tx = fx.app.begin_tenant(fx.tenant, None).await?;
    for key in &keys {
        fx.store.lock().stored.insert(key.clone(), Vec::new());
        enqueue_object_deletion(&mut tx, key).await?;
    }
    tx.commit().await?;

    let mut sweepers = tokio::task::JoinSet::new();
    let id = fx.store.id()?;
    for _ in 0..3 {
        let (pool, store, tenant) = (fx.maint.clone(), fx.store.client.clone(), fx.tenant);
        sweepers.spawn(async move { delete_tenant_objects(&pool, &store, id, tenant).await });
    }
    let mut total = 0;
    while let Some(report) = sweepers.join_next().await {
        total += report??.deleted;
    }
    assert_eq!(usize::try_from(total)?, FILES);
    let expected: BTreeMap<String, usize> = keys.into_iter().map(|key| (key, 1)).collect();
    assert_eq!(fx.store.deletes(fx.tenant), expected);
    assert!(fx.queued().await?.is_empty());
    Ok(())
}

/// No code copies a row today; this is what would happen to the copy.
#[tokio::test]
async fn an_object_another_row_still_names_is_kept_until_that_row_goes() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let [shared, shared_page] = ["shared", "shared-page"].map(|name| fx.key(name));
    let attachment = Attachment {
        pages: vec![shared_page.clone()],
        ..Attachment::default()
    };
    let first = fx.attach(&shared, &attachment).await?;
    fx.attach(&shared, &attachment).await?;
    let (project, project_file) = fx.project_with_file("in-project").await?;
    let copy = fx.attach(&project_file, &Attachment::default()).await?;
    let photo = fx.member_with_photo().await?;
    let mut tx = fx.app.begin_tenant(fx.tenant, None).await?;
    enqueue_object_deletion(&mut tx, &photo).await?;
    tx.commit().await?;

    fx.run(&format!(
        "DELETE FROM chat_attachments WHERE id IN ('{first}', '{copy}') AND tenant_id = $1 AND user_id = $2"
    ))
    .await?;
    let kept = ObjectReport {
        kept: 4,
        ..ObjectReport::default()
    };
    assert_eq!(fx.delete().await?, kept);
    for key in [&shared, &shared_page, &project_file, &photo] {
        assert!(fx.store.has(key), "{key}");
    }

    fx.run("DELETE FROM chat_attachments WHERE tenant_id = $1 AND user_id = $2")
        .await?;
    fx.run(&format!(
        "DELETE FROM projects WHERE id = '{project}' AND tenant_id = $1 AND $2::uuid IS NOT NULL"
    ))
    .await?;
    assert_eq!(fx.delete().await?, deleted(3));
    assert!(fx.store.has(&photo));
    Ok(())
}

#[tokio::test]
async fn a_key_outside_the_tenant_is_never_deleted() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (other, _) = fx.second_tenant().await?;
    let (foreign, own) = (format!("tenants/{other}/files/private"), fx.key("own"));
    for key in [&foreign, &own] {
        fx.attach(key, &Attachment::default()).await?;
    }
    fx.run("DELETE FROM chat_attachments WHERE tenant_id = $1 AND user_id = $2")
        .await?;
    let report = fx.delete().await?;
    assert_eq!((report.deleted, report.failed), (1, 1));
    assert!(fx.store.has(&foreign));
    assert!(!fx.store.has(&own));
    Ok(())
}

/// The row is gone from the sweep's sight only while somebody holds it, and for a limited time.
#[tokio::test]
async fn a_file_a_turn_has_accepted_is_kept_until_its_time_is_over() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat().await?;
    let key = fx.key("accepted");
    let in_chat = Attachment {
        chat: Some(chat),
        ..Attachment::default()
    };
    let file = fx.attach(&key, &in_chat).await?;
    fx.run("UPDATE chat_sessions SET deleted_at = now() WHERE tenant_id = $1 AND user_id = $2")
        .await?;
    // The turn has not committed yet when the sweep gets to the row.
    let reserve = format!(
        "UPDATE chat_attachments SET reserved_until = now() + interval '1 hour' WHERE id = '{file}'"
    );
    let mut accepting = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
    sqlx::query(&reserve).execute(accepting.conn()).await?;
    let accept = async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        accepting.commit().await?;
        TestResult::Ok(())
    };
    let (purged, accepted) = tokio::join!(fx.purge(), accept);
    accepted?;
    assert_eq!(purged?, 0);
    assert_eq!(fx.purge().await?, 0);

    // A turn that crashed never stores a message, and its time passes all the same.
    fx.run(
        "UPDATE chat_attachments SET reserved_until = now() - interval '1 second' \
         WHERE tenant_id = $1 AND user_id = $2",
    )
    .await?;
    assert_eq!(fx.purge().await?, 1);
    assert_eq!(fx.queued().await?, set([&key]));
    Ok(())
}

#[tokio::test]
async fn a_key_waits_for_the_store_it_was_queued_for() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let expired = Attachment {
        expires_in: Some(-1),
        ..Attachment::default()
    };
    let (old, new) = (fx.key("old"), fx.key("new"));
    fx.attach(&old, &expired).await?;
    assert_eq!(fx.purge().await?, 1);

    // The API and the worker move to an empty store before the worker got to the key.
    let empty = Store::start().await?;
    register_store(&fx.app, &empty.client).await?;
    let report = delete_objects(&fx.maint, &empty.client).await?;
    assert!(report.elsewhere >= 1, "{report:?}");
    assert_eq!(report.deleted, 0);
    assert_eq!(fx.queued().await?, set([&old]));
    assert!(fx.store.has(&old));

    // What is queued from now on is for the new store.
    fx.attach(&new, &expired).await?;
    empty
        .client
        .put(&new, b"bytes", "text/plain")
        .await
        .map_err(|err| err.code.as_str())?;
    assert_eq!(fx.purge().await?, 1);

    // A worker started on the old store finishes what was meant for it, and nothing else.
    assert!(delete_objects(&fx.maint, &fx.store.client).await?.deleted >= 1);
    assert_eq!(fx.queued().await?, set([&new]));
    assert!(!fx.store.has(&old) && empty.has(&new));
    let done = delete_objects(&fx.maint, &fx.store.client).await;
    assert!(matches!(done, Err(WorkerError::WrongStore)), "{done:?}");

    assert!(delete_objects(&fx.maint, &empty.client).await?.deleted >= 1);
    assert!(fx.queued().await?.is_empty() && !empty.has(&new));

    // Going back is the same store again, with the keys that wait for it.
    register_store(&fx.app, &fx.store.client).await?;
    fx.attach(&old, &expired).await?;
    fx.purge().await?;
    register_store(&fx.app, &empty.client).await?;
    register_store(&fx.app, &fx.store.client).await?;
    assert!(delete_objects(&fx.maint, &fx.store.client).await?.deleted >= 1);
    assert!(fx.queued().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_key_queued_before_any_store_was_registered_belongs_to_the_first_one() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    fx.forget_the_store().await?;
    let key = fx.key("early");
    let expired = Attachment {
        expires_in: Some(-1),
        ..Attachment::default()
    };
    fx.attach(&key, &expired).await?;
    fx.purge().await?;
    register_store(&fx.app, &fx.store.client).await?;
    let empty = Store::start().await?;
    register_store(&fx.app, &empty.client).await?;
    delete_objects(&fx.maint, &empty.client).await?;
    assert_eq!(fx.queued().await?, set([&key]));
    delete_objects(&fx.maint, &fx.store.client).await?;
    assert!(fx.queued().await?.is_empty());
    assert!(!fx.store.has(&key));
    Ok(())
}

#[tokio::test]
async fn servers_that_start_together_agree_on_the_id_of_the_store() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    fx.forget_the_store().await?;
    let empty = Store::start().await?;
    let key = fx.key("between");
    let expired = Attachment {
        expires_in: Some(-1),
        ..Attachment::default()
    };
    // The first has seen that the store carries no id, and is about to give it one.
    empty.hold(Method::PUT, "system/store-id");
    let second = async {
        empty.held().await?;
        let register = register_store(&fx.app, &empty.client);
        tokio::pin!(register);
        let early = tokio::time::timeout(Duration::from_millis(500), &mut register).await;
        // What is deleted now is for whatever store is registered now.
        fx.attach(&key, &expired).await?;
        fx.purge().await?;
        empty.release();
        match early {
            Ok(done) => done?,
            Err(_) => register.await?,
        }
        TestResult::Ok(())
    };
    let (first, second) = tokio::join!(register_store(&fx.app, &empty.client), second);
    second?;
    first?;
    let registered: Uuid = sqlx::query_scalar("SELECT store_id FROM object_store_identities")
        .fetch_one(fx.app.raw_pool())
        .await?;
    assert_eq!(registered, empty.id()?);
    let report = delete_objects(&fx.maint, &empty.client).await?;
    assert!(fx.queued().await?.is_empty(), "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_store_that_does_not_answer_holds_no_other_server_up() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    for (method, key) in [
        (Method::GET, "system/store-id"),
        (Method::PUT, "system/store-id"),
    ] {
        let hanging = Store::start().await?;
        hanging.hold(method.clone(), key);
        let register = register_store(&fx.app, &hanging.client);
        let given_up = tokio::time::timeout(Duration::from_secs(8), register).await?;
        let is_unreadable = matches!(given_up, Err(WorkerError::StoreUnreadable(_)));
        assert!(is_unreadable, "{method}: {given_up:?}");
        register_store(&fx.app, &fx.store.client).await?;
        // Once it answers, it is registered like any other.
        register_store(&fx.app, &hanging.client).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_key_committed_after_the_first_registration_belongs_to_that_store() -> TestResult {
    for moved in [false, true] {
        let Some(fx) = Fx::new().await? else {
            return Ok(());
        };
        fx.forget_the_store().await?;
        let key = fx.key("late");
        fx.store_object(&key).await?;
        let mut deleting = fx.app.begin_tenant(fx.tenant, None).await?;
        enqueue_object_deletion(&mut deleting, &key).await?;
        register_store(&fx.app, &fx.store.client).await?;
        let other = Store::start().await?;
        if moved {
            register_store(&fx.app, &other.client).await?;
        }
        deleting.commit().await?;

        if moved {
            // Not there, which would count as deleted.
            let report = delete_objects(&fx.maint, &other.client).await?;
            assert!(report.elsewhere >= 1, "{report:?}");
            assert_eq!(fx.queued().await?, set([&key]));
        }
        assert!(fx.store.has(&key));
        delete_objects(&fx.maint, &fx.store.client).await?;
        assert!(fx.queued().await?.is_empty(), "moved {moved}");
        assert!(!fx.store.has(&key));
    }
    Ok(())
}

/// The whole worker path, over every tenant in the database.
#[tokio::test]
async fn a_deleted_tenants_objects_go_and_only_from_the_servers_store() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let [expired, kept] = ["expired", "kept"].map(|name| fx.key(name));
    let photo = fx.member_with_photo().await?;
    let attachment = Attachment {
        expires_in: Some(-1),
        ..Attachment::default()
    };
    fx.attach(&expired, &attachment).await?;
    assert!(purge_rows(&fx.maint).await? >= 1);
    assert!(fx.queued().await?.contains(&expired));

    fx.run("DELETE FROM tenant_memberships WHERE tenant_id = $1 AND user_id = $2")
        .await?;
    let removed = sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(fx.tenant.as_uuid())
        .execute(fx.app.raw_pool())
        .await?;
    assert_eq!(removed.rows_affected(), 1);
    assert_eq!(fx.queued().await?, set([&expired, &photo]));
    fx.store_object(&kept).await?;

    // The server moved from `before` to `fx.store`; a worker left on either wrong store stops.
    let before = Store::start().await?;
    register_store(&fx.app, &before.client).await?;
    register_store(&fx.app, &fx.store.client).await?;
    for wrong in [&before, &Store::start().await?] {
        let refused = delete_objects(&fx.maint, &wrong.client).await;
        assert!(
            matches!(refused, Err(WorkerError::WrongStore)),
            "{refused:?}"
        );
    }
    assert_eq!(fx.queued().await?, set([&expired, &photo]));
    fx.store.fail(true);
    let unreadable = delete_objects(&fx.maint, &fx.store.client).await;
    assert!(
        matches!(unreadable, Err(WorkerError::StoreUnreadable(_))),
        "{unreadable:?}"
    );
    fx.store.fail(false);

    // A restarted server keeps the id, so the worker goes on without a pause.
    register_store(&fx.app, &fx.store.client).await?;
    assert!(delete_objects(&fx.maint, &fx.store.client).await?.deleted >= 2);
    assert!(fx.queued().await?.is_empty());
    assert!(!fx.store.has(&expired) && !fx.store.has(&photo));
    assert!(fx.store.has(&kept));
    Ok(())
}
