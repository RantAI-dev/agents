//! Bounded, process-local TTL cache for a *successfully verified* live `tools/list` result.
//!
//! One chat turn can resolve several tools on the same server; without a cache each tool call pays
//! for a full `tools/list` round trip. The cache never stores a failure, so a transient upstream
//! error can never be replayed as if it were a verified schema, and it is invalidated whenever a
//! server is synced, updated, or deleted.
//!
//! The key includes the credential scope, because two members of the same tenant can see different
//! tools when they hold different personal credentials.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use agents_mcp::McpRemoteTool;
use uuid::Uuid;

/// Short enough that a schema change is noticed within one conversation, long enough that a
/// multi-tool turn is a single discovery.
const TTL: Duration = Duration::from_secs(30);
/// Hard ceiling on cached servers; the oldest entry is evicted when it is reached.
const MAX_ENTRIES: usize = 512;

#[derive(Clone)]
struct Entry {
    stored_at: Instant,
    tools: Vec<McpRemoteTool>,
}

type Key = (Uuid, Uuid, String);

fn store() -> &'static Mutex<HashMap<Key, Entry>> {
    static STORE: OnceLock<Mutex<HashMap<Key, Entry>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Returns a cached tool list when it is still fresh, dropping the entry otherwise.
pub(crate) fn get(tenant: Uuid, server: Uuid, scope: &str) -> Option<Vec<McpRemoteTool>> {
    let mut guard = store().lock().ok()?;
    let key = (tenant, server, scope.to_owned());
    match guard.get(&key) {
        Some(entry) if entry.stored_at.elapsed() < TTL => Some(entry.tools.clone()),
        Some(_) => {
            guard.remove(&key);
            None
        }
        None => None,
    }
}

/// Caches one verified tool list. Called only after a successful, complete `tools/list` walk.
pub(crate) fn put(tenant: Uuid, server: Uuid, scope: &str, tools: Vec<McpRemoteTool>) {
    let Ok(mut guard) = store().lock() else {
        return;
    };
    if guard.len() >= MAX_ENTRIES {
        evict_oldest(&mut guard);
    }
    guard.insert(
        (tenant, server, scope.to_owned()),
        Entry {
            stored_at: Instant::now(),
            tools,
        },
    );
}

/// Drops every credential scope for one server: a sync, rename, disable, or delete must not leave
/// a stale schema readable by the next call.
pub(crate) fn invalidate_server(tenant: Uuid, server: Uuid) {
    let Ok(mut guard) = store().lock() else {
        return;
    };
    guard.retain(|(entry_tenant, entry_server, _), _| {
        !(*entry_tenant == tenant && *entry_server == server)
    });
}

fn evict_oldest(guard: &mut HashMap<Key, Entry>) {
    let oldest = guard
        .iter()
        .min_by_key(|(_, entry)| entry.stored_at)
        .map(|(key, _)| key.clone());
    if let Some(key) = oldest {
        guard.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(name: &str) -> McpRemoteTool {
        McpRemoteTool {
            name: name.to_owned(),
            description: None,
            input_schema: Some(json!({ "type": "object" })),
            annotations: agents_mcp::McpToolAnnotations::default(),
        }
    }

    #[test]
    fn entries_are_scoped_by_tenant_server_and_credential_scope() {
        let tenant = Uuid::now_v7();
        let server = Uuid::now_v7();
        put(tenant, server, "personal:a", vec![tool("one")]);
        assert_eq!(
            get(tenant, server, "personal:a").map(|tools| tools.len()),
            Some(1)
        );
        assert!(get(tenant, server, "personal:b").is_none());
        assert!(get(Uuid::now_v7(), server, "personal:a").is_none());
        invalidate_server(tenant, server);
        assert!(get(tenant, server, "personal:a").is_none());
    }

    #[test]
    fn eviction_keeps_the_cache_bounded() {
        let tenant = Uuid::now_v7();
        for _ in 0..MAX_ENTRIES {
            put(tenant, Uuid::now_v7(), "tenant_service", vec![tool("x")]);
        }
        put(tenant, Uuid::now_v7(), "tenant_service", vec![tool("y")]);
        let len = store().lock().map(|guard| guard.len()).unwrap_or(0);
        assert!(len <= MAX_ENTRIES, "cache grew to {len}");
    }
}
