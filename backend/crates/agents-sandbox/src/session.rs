//! Tenant- and user-scoped CubeSandbox microVM session registry with per-session
//! serialization, bounded LRU eviction, and hard TTL expiration.
//!
//! Security invariant: sessions are ALWAYS keyed by `(tenant_id, user_id, session_id, template)`.
//! Two tenants or two users passing the same `session_id` never share a microVM.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agents_kernel::{TenantId, UserId};
use serde_json::json;
use tokio::sync::Mutex as AsyncMutex;

use crate::cubesandbox::{CubeSandboxClient, SandboxHandle};
use crate::executor::{CodeLanguage, CodeRunResult, SandboxExecError};

pub const MAX_SESSION_ID_LEN: usize = 128;

/// Validated caller-owned session scope. Enforces tenant and user ownership at the type level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxSessionScope {
    tenant_id: TenantId,
    user_id: UserId,
    session_id: String,
}

impl SandboxSessionScope {
    /// Creates a validated session scope. Returns `None` if `session_id` is empty, exceeds
    /// 128 characters, or contains characters outside `[A-Za-z0-9_.:-]`.
    #[must_use]
    pub fn new(tenant_id: TenantId, user_id: UserId, session_id: &str) -> Option<Self> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_SESSION_ID_LEN {
            return None;
        }
        if !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
        {
            return None;
        }
        Some(Self {
            tenant_id,
            user_id,
            session_id: trimmed.to_owned(),
        })
    }

    #[must_use]
    pub const fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    #[must_use]
    pub const fn user_id(&self) -> UserId {
        self.user_id
    }

    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct SandboxSessionKey {
    pub(crate) tenant_id: TenantId,
    pub(crate) user_id: UserId,
    pub(crate) session_id: String,
    pub(crate) template: String,
}

impl SandboxSessionKey {
    pub(crate) fn from_scope(scope: &SandboxSessionScope, template: &str) -> Self {
        Self {
            tenant_id: scope.tenant_id,
            user_id: scope.user_id,
            session_id: scope.session_id.clone(),
            template: template.to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SessionRecord {
    pub(crate) sandbox_id: String,
    pub(crate) access_token: String,
    pub(crate) created_at: Instant,
    pub(crate) last_used_at: Instant,
    pub(crate) paused: bool,
    pub(crate) exec_count: u64,
}

impl SessionRecord {
    pub(crate) fn is_expired(&self, max_ttl: Duration) -> bool {
        self.created_at.elapsed() >= max_ttl
    }
}

#[derive(Debug)]
struct SessionSlot {
    lock: Arc<AsyncMutex<Option<SessionRecord>>>,
    last_touched: Instant,
}

/// Concurrent per-session slot registry for CubeSandbox KVM microVMs.
///
/// The outer map mutex is held only for nanosecond map operations — never across HTTP calls.
/// Each session key gets its own `tokio::sync::Mutex<Option<SessionRecord>>`, so concurrent
/// runs on the same session serialize cleanly without double-spawning, while independent
/// sessions run in full parallelism.
#[derive(Debug, Clone, Default)]
pub(crate) struct SandboxSessionPool {
    slots: Arc<Mutex<HashMap<SandboxSessionKey, SessionSlot>>>,
}

impl SandboxSessionPool {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Returns the per-session async mutex, inserting an empty slot if absent.
    pub(crate) fn slot_for(
        &self,
        key: &SandboxSessionKey,
    ) -> Arc<AsyncMutex<Option<SessionRecord>>> {
        let now = Instant::now();
        let Ok(mut map) = self.slots.lock() else {
            return Arc::new(AsyncMutex::new(None));
        };
        if let Some(existing) = map.get_mut(key) {
            existing.last_touched = now;
            return Arc::clone(&existing.lock);
        }
        let lock = Arc::new(AsyncMutex::new(None));
        map.insert(
            key.clone(),
            SessionSlot {
                lock: Arc::clone(&lock),
                last_touched: now,
            },
        );
        lock
    }

    /// Removes and returns all slots matching `(tenant_id, user_id, session_id)` across all
    /// templates so the caller can destroy their microVMs outside the map lock.
    pub(crate) fn take_matching(
        &self,
        scope: &SandboxSessionScope,
    ) -> Vec<Arc<AsyncMutex<Option<SessionRecord>>>> {
        let Ok(mut map) = self.slots.lock() else {
            return Vec::new();
        };
        let keys: Vec<SandboxSessionKey> = map
            .keys()
            .filter(|k| {
                k.tenant_id == scope.tenant_id
                    && k.user_id == scope.user_id
                    && k.session_id == scope.session_id
            })
            .cloned()
            .collect();
        let mut out = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(slot) = map.remove(&key) {
                out.push(slot.lock);
            }
        }
        out
    }

    /// Clones slot handles matching `(tenant_id, user_id, session_id)` without removing them
    /// (used for explicit pause).
    pub(crate) fn slots_matching(
        &self,
        scope: &SandboxSessionScope,
    ) -> Vec<Arc<AsyncMutex<Option<SessionRecord>>>> {
        let Ok(map) = self.slots.lock() else {
            return Vec::new();
        };
        map.iter()
            .filter(|(k, _)| {
                k.tenant_id == scope.tenant_id
                    && k.user_id == scope.user_id
                    && k.session_id == scope.session_id
            })
            .map(|(_, slot)| Arc::clone(&slot.lock))
            .collect()
    }

    /// Evicts the least-recently-touched slots other than `keep_key` when the pool exceeds
    /// `max_sessions`. Returns evicted slot locks so the caller can destroy their microVMs.
    pub(crate) fn evict_lru_over(
        &self,
        max_sessions: usize,
        keep_key: &SandboxSessionKey,
    ) -> Vec<Arc<AsyncMutex<Option<SessionRecord>>>> {
        let Ok(mut map) = self.slots.lock() else {
            return Vec::new();
        };
        if map.len() <= max_sessions {
            return Vec::new();
        }
        let excess = map.len().saturating_sub(max_sessions);
        let mut candidates: Vec<(SandboxSessionKey, Instant)> = map
            .iter()
            .filter(|(k, _)| *k != keep_key)
            .map(|(k, s)| (k.clone(), s.last_touched))
            .collect();
        candidates.sort_by_key(|(_, touched)| *touched);

        let mut evicted = Vec::new();
        for (key, _) in candidates.into_iter().take(excess) {
            if let Some(slot) = map.remove(&key) {
                evicted.push(slot.lock);
            }
        }
        evicted
    }

    /// Snapshots all current `(key, slot)` entries for lazy TTL expiration checks.
    pub(crate) fn snapshot_slots(
        &self,
    ) -> Vec<(SandboxSessionKey, Arc<AsyncMutex<Option<SessionRecord>>>)> {
        let Ok(map) = self.slots.lock() else {
            return Vec::new();
        };
        map.iter()
            .map(|(k, s)| (k.clone(), Arc::clone(&s.lock)))
            .collect()
    }

    /// Removes a key only if it is currently empty (non-blocking best-effort cleanup).
    pub(crate) fn prune_if_empty(&self, key: &SandboxSessionKey) {
        let Ok(mut map) = self.slots.lock() else {
            return;
        };
        let is_empty = map
            .get(key)
            .and_then(|slot| slot.lock.try_lock().ok().map(|guard| guard.is_none()))
            .unwrap_or(false);
        if is_empty {
            map.remove(key);
        }
    }

    /// Counts sessions currently holding a live or paused microVM record.
    #[must_use]
    pub(crate) fn active_count(&self) -> u32 {
        let Ok(map) = self.slots.lock() else {
            return 0;
        };
        let count = map
            .values()
            .filter(|slot| match slot.lock.try_lock() {
                Ok(guard) => guard.is_some(),
                Err(_) => true,
            })
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }
}

impl CubeSandboxClient {
    /// Destroys any tracked session microVMs whose hard wall-clock TTL (`session_max_ttl_secs`)
    /// has elapsed. Uses non-blocking `try_lock` per slot so in-flight runs are never stalled.
    pub async fn reap_expired_sessions(&self) -> usize {
        let max_ttl = Duration::from_secs(self.config.session_max_ttl_secs);
        let snapshot = self.sessions.snapshot_slots();
        let mut reaped = 0_usize;
        for (key, slot) in snapshot {
            let expired_id = {
                let Ok(mut guard) = slot.try_lock() else {
                    continue;
                };
                if guard.as_ref().is_some_and(|r| r.is_expired(max_ttl)) {
                    guard.take().map(|r| r.sandbox_id)
                } else {
                    None
                }
            };
            if let Some(sandbox_id) = expired_id {
                self.destroy_sandbox(&sandbox_id).await;
                self.sessions.prune_if_empty(&key);
                reaped = reaped.saturating_add(1);
            }
        }
        reaped
    }

    /// Executes code inside a persistent, tenant- and user-scoped CubeSandbox KVM microVM with
    /// native `cube-lifecycle-manager` auto-pause (`onTimeout: "pause"`, `autoResume: true`).
    ///
    /// - Reuses the existing microVM for `(tenant, user, session_id, template)`, transparently
    ///   resuming from memory snapshot via `POST /sandboxes/{id}/connect` if auto-paused.
    /// - Serializes concurrent runs on the same session key via a per-session async mutex so
    ///   concurrent requests never double-spawn orphan microVMs.
    /// - Evicts and destroys the microVM on explicit `reset_session` or execution timeout.
    pub async fn run_code_in_session(
        &self,
        scope: &SandboxSessionScope,
        language: CodeLanguage,
        source: &str,
        reset_session: bool,
    ) -> Result<CodeRunResult, SandboxExecError> {
        let _ = self.reap_expired_sessions().await;

        let template = self.template_for_language(language).to_owned();
        let key = SandboxSessionKey::from_scope(scope, &template);
        let slot = self.sessions.slot_for(&key);
        let idle_secs = self.config.idle_pause_secs;
        let max_ttl = Duration::from_secs(self.config.session_max_ttl_secs);

        // Hold only the per-session async lock across the turn so independent sessions run
        // in parallel while same-session requests serialize without double-spawning.
        let mut guard = slot.lock().await;

        if reset_session && let Some(prev) = guard.take() {
            self.destroy_sandbox(&prev.sandbox_id).await;
        }

        let mut reused = false;
        let mut active_handle: Option<SandboxHandle> = None;

        if let Some(existing) = guard.as_mut() {
            if existing.is_expired(max_ttl) {
                let stale_id = existing.sandbox_id.clone();
                *guard = None;
                self.destroy_sandbox(&stale_id).await;
            } else {
                match self.connect_sandbox(&existing.sandbox_id, idle_secs).await {
                    Ok(Some(connected)) => {
                        let token = if connected.access_token.is_empty() {
                            existing.access_token.clone()
                        } else {
                            connected.access_token.clone()
                        };
                        existing.access_token = token.clone();
                        existing.last_used_at = Instant::now();
                        existing.paused = false;
                        reused = true;
                        active_handle = Some(SandboxHandle {
                            sandbox_id: existing.sandbox_id.clone(),
                            access_token: token,
                        });
                    }
                    Ok(None) => {
                        // Evicted or expired server-side: transparently allocate a fresh VM.
                        *guard = None;
                    }
                    Err(err) => return Err(err),
                }
            }
        }

        let handle = if let Some(h) = active_handle {
            h
        } else {
            // Enforce bounded LRU session cap before creating a new microVM.
            let evicted_slots = self.sessions.evict_lru_over(self.config.max_sessions, &key);
            for evicted in evicted_slots {
                let id_opt = {
                    let mut eg = evicted.lock().await;
                    eg.take().map(|r| r.sandbox_id)
                };
                if let Some(evicted_id) = id_opt {
                    self.destroy_sandbox(&evicted_id).await;
                }
            }

            let meta = json!({
                "rantai_tenant_id": scope.tenant_id().as_uuid().to_string(),
                "rantai_user_id": scope.user_id().as_uuid().to_string(),
                "rantai_session_id": scope.session_id(),
            });
            let created = self
                .create_sandbox_with_lifecycle(
                    &template,
                    idle_secs,
                    self.config.auto_pause,
                    Some(meta),
                )
                .await?;
            if let Err(err) = self.ensure_work_dirs(&created).await {
                self.destroy_sandbox(&created.sandbox_id).await;
                return Err(err);
            }
            let now = Instant::now();
            *guard = Some(SessionRecord {
                sandbox_id: created.sandbox_id.clone(),
                access_token: created.access_token.clone(),
                created_at: now,
                last_used_at: now,
                paused: false,
                exec_count: 0,
            });
            created
        };

        let result = self
            .execute_code_on_handle(&handle, language, source, reused)
            .await;

        match result {
            Ok(run) => {
                if run.timed_out {
                    // A timed-out microVM may have runaway background processes; tear it down
                    // cleanly so the next turn starts from a known-good state.
                    *guard = None;
                    self.destroy_sandbox(&handle.sandbox_id).await;
                } else if let Some(rec) = guard.as_mut() {
                    rec.last_used_at = Instant::now();
                    rec.exec_count = rec.exec_count.saturating_add(1);
                }
                Ok(run)
            }
            Err(err) => {
                // On transport/envd failure against a reused sandbox, drop the broken handle so
                // the user's next click recovers automatically.
                if reused {
                    *guard = None;
                    self.destroy_sandbox(&handle.sandbox_id).await;
                }
                Err(err)
            }
        }
    }

    /// Immediately pauses all microVMs belonging to `(tenant_id, user_id, session_id)` via
    /// `POST /sandboxes/{id}/pause`, freeing host RAM while keeping memory snapshots intact.
    pub async fn pause_session(&self, scope: &SandboxSessionScope) -> usize {
        let slots = self.sessions.slots_matching(scope);
        let mut paused = 0_usize;
        for slot in slots {
            let mut guard = slot.lock().await;
            if let Some(rec) = guard.as_mut()
                && !rec.paused
                && self.pause_sandbox(&rec.sandbox_id).await
            {
                rec.paused = true;
                paused = paused.saturating_add(1);
            }
        }
        paused
    }

    /// Destroys all microVMs belonging to `(tenant_id, user_id, session_id)` and removes them
    /// from the session registry.
    pub async fn destroy_session(&self, scope: &SandboxSessionScope) -> usize {
        let slots = self.sessions.take_matching(scope);
        let mut destroyed = 0_usize;
        for slot in slots {
            let id_opt = {
                let mut guard = slot.lock().await;
                guard.take().map(|r| r.sandbox_id)
            };
            if let Some(sandbox_id) = id_opt {
                self.destroy_sandbox(&sandbox_id).await;
                destroyed = destroyed.saturating_add(1);
            }
        }
        destroyed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_scope_rejects_invalid_and_separates_tenants_and_users() -> Result<(), &'static str> {
        let t1 = TenantId::new();
        let t2 = TenantId::new();
        let u1 = UserId::new();
        let u2 = UserId::new();

        assert!(SandboxSessionScope::new(t1, u1, "").is_none());
        assert!(SandboxSessionScope::new(t1, u1, "   ").is_none());
        assert!(SandboxSessionScope::new(t1, u1, "../escape").is_none());
        assert!(SandboxSessionScope::new(t1, u1, "has space").is_none());
        assert!(SandboxSessionScope::new(t1, u1, &"a".repeat(129)).is_none());

        let s1 = SandboxSessionScope::new(t1, u1, "conv:abc-123").ok_or("s1")?;
        let s2 = SandboxSessionScope::new(t2, u1, "conv:abc-123").ok_or("s2")?;
        let s3 = SandboxSessionScope::new(t1, u2, "conv:abc-123").ok_or("s3")?;

        let k1 = SandboxSessionKey::from_scope(&s1, "rantai-py");
        let k2 = SandboxSessionKey::from_scope(&s2, "rantai-py");
        let k3 = SandboxSessionKey::from_scope(&s3, "rantai-py");
        let k4 = SandboxSessionKey::from_scope(&s1, "rantai-web");

        assert_ne!(k1, k2, "different tenants must never collide");
        assert_ne!(k1, k3, "different users must never collide");
        assert_ne!(k1, k4, "different templates must never collide");
        Ok(())
    }
}
