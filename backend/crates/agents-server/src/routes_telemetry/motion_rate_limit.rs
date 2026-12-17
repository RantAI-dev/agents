//! Per-user in-process request limiter for Motion pilot telemetry samples.
//!
//! Mirrors the existing `try_slots`/`OnceLock<Mutex<HashMap>>` limiter pattern in routing try
//! endpoints: a fixed window per user, bounded map and a `Retry-After` hint on refusal.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use uuid::Uuid;

const MAX_REQUESTS: u32 = 60;
const WINDOW: Duration = Duration::from_secs(60);
const MAX_TRACKED_USERS: usize = 4_096;

#[derive(Debug, Clone, Copy)]
struct Window {
    started: Instant,
    count: u32,
}

static WINDOWS: OnceLock<Mutex<HashMap<Uuid, Window>>> = OnceLock::new();

fn windows() -> &'static Mutex<HashMap<Uuid, Window>> {
    WINDOWS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Counts one request for the user. `Err` carries the `Retry-After` value in whole seconds.
pub(super) fn check(user_id: Uuid) -> Result<(), u64> {
    let now = Instant::now();
    let Ok(mut map) = windows().lock() else {
        return Ok(());
    };
    if map.len() >= MAX_TRACKED_USERS {
        map.retain(|_, window| now.duration_since(window.started) < WINDOW);
    }
    let window = map.entry(user_id).or_insert(Window {
        started: now,
        count: 0,
    });
    if now.duration_since(window.started) >= WINDOW {
        window.started = now;
        window.count = 0;
    }
    if window.count >= MAX_REQUESTS {
        let elapsed = now.duration_since(window.started);
        let remaining = WINDOW.saturating_sub(elapsed).as_secs().max(1);
        return Err(remaining);
    }
    window.count = window.count.saturating_add(1);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_is_allowed_up_to_the_window_cap() {
        let user = Uuid::now_v7();
        for _ in 0..MAX_REQUESTS {
            assert!(check(user).is_ok());
        }
        let mut retry = 0;
        if let Err(value) = check(user) {
            retry = value;
        }
        assert!((1..=60).contains(&retry), "over cap must be refused");

        let other = Uuid::now_v7();
        assert!(check(other).is_ok(), "limits are per user");
    }
}
