//! Thread-safe per-`(provider, model)` circuit breaker.
//!
//! Consecutive failures open the circuit; after a cooldown one probe is admitted (half-open).
//! A successful probe closes it, a failed one reopens it. The mutex is never held across I/O.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderModel {
    pub provider: String,
    pub model: String,
}

impl ProviderModel {
    #[must_use]
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CircuitBreakerConfig {
    /// Consecutive failures before the circuit opens.
    pub failure_threshold: u32,
    pub cooldown: Duration,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 5,
            cooldown: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerState {
    Closed,
    Open,
    HalfOpen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("circuit breaker is open for this provider and model")]
pub struct CircuitOpen;

#[derive(Debug, Clone, Copy)]
enum Phase {
    Closed,
    Open { opened_at: Instant },
    HalfOpen { probe_in_flight: bool },
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    failures: u32,
    phase: Phase,
}

impl Default for Entry {
    fn default() -> Self {
        Self {
            failures: 0,
            phase: Phase::Closed,
        }
    }
}

#[derive(Debug)]
pub struct CircuitBreaker {
    config: CircuitBreakerConfig,
    entries: Mutex<HashMap<ProviderModel, Entry>>,
}

impl Default for CircuitBreaker {
    fn default() -> Self {
        Self::new(CircuitBreakerConfig::default())
    }
}

impl CircuitBreaker {
    #[must_use]
    pub fn new(config: CircuitBreakerConfig) -> Self {
        Self {
            config,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Admits a request, or opens the gate after the cooldown by allowing exactly one probe.
    ///
    /// # Errors
    /// Returns [`CircuitOpen`] while the circuit is open or its probe is already in flight.
    pub fn check(&self, key: &ProviderModel) -> Result<(), CircuitOpen> {
        let mut entries = self.lock_entries();
        let entry = entries.entry(key.clone()).or_default();
        match entry.phase {
            Phase::Closed => Ok(()),
            Phase::Open { opened_at } => {
                if opened_at.elapsed() >= self.config.cooldown {
                    entry.phase = Phase::HalfOpen {
                        probe_in_flight: true,
                    };
                    Ok(())
                } else {
                    Err(CircuitOpen)
                }
            }
            Phase::HalfOpen {
                probe_in_flight: true,
            } => Err(CircuitOpen),
            Phase::HalfOpen {
                probe_in_flight: false,
            } => {
                entry.phase = Phase::HalfOpen {
                    probe_in_flight: true,
                };
                Ok(())
            }
        }
    }

    pub fn record_success(&self, key: &ProviderModel) {
        let mut entries = self.lock_entries();
        entries.insert(
            key.clone(),
            Entry {
                failures: 0,
                phase: Phase::Closed,
            },
        );
    }

    pub fn record_failure(&self, key: &ProviderModel) {
        let mut entries = self.lock_entries();
        let entry = entries.entry(key.clone()).or_default();
        match entry.phase {
            Phase::Closed => {
                entry.failures = entry.failures.saturating_add(1);
                if entry.failures >= self.config.failure_threshold {
                    entry.phase = Phase::Open {
                        opened_at: Instant::now(),
                    };
                }
            }
            Phase::HalfOpen { .. } => {
                entry.failures = self.config.failure_threshold;
                entry.phase = Phase::Open {
                    opened_at: Instant::now(),
                };
            }
            Phase::Open { .. } => {}
        }
    }

    #[must_use]
    pub fn snapshot(&self, key: &ProviderModel) -> BreakerState {
        let entries = self.lock_entries();
        match entries.get(key).map(|entry| entry.phase) {
            Some(Phase::Closed) | None => BreakerState::Closed,
            Some(Phase::Open { .. }) => BreakerState::Open,
            Some(Phase::HalfOpen { .. }) => BreakerState::HalfOpen,
        }
    }

    #[must_use]
    pub fn failure_count(&self, key: &ProviderModel) -> u32 {
        self.lock_entries()
            .get(key)
            .map_or(0, |entry| entry.failures)
    }

    fn lock_entries(&self) -> std::sync::MutexGuard<'_, HashMap<ProviderModel, Entry>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_threshold_opens_then_cooldown_allows_one_probe() {
        let breaker = CircuitBreaker::new(CircuitBreakerConfig {
            failure_threshold: 2,
            cooldown: Duration::from_millis(10),
        });
        let key = ProviderModel::new("openai", "gpt-test");
        assert_eq!(breaker.snapshot(&key), BreakerState::Closed);
        assert!(breaker.check(&key).is_ok());
        breaker.record_failure(&key);
        assert_eq!(breaker.snapshot(&key), BreakerState::Closed);
        breaker.record_failure(&key);
        assert_eq!(breaker.snapshot(&key), BreakerState::Open);
        assert!(breaker.check(&key).is_err());
        std::thread::sleep(Duration::from_millis(20));
        assert!(breaker.check(&key).is_ok());
        assert_eq!(breaker.snapshot(&key), BreakerState::HalfOpen);
        assert!(breaker.check(&key).is_err());
        breaker.record_success(&key);
        assert_eq!(breaker.snapshot(&key), BreakerState::Closed);
        assert_eq!(breaker.failure_count(&key), 0);

        // A failed probe reopens the circuit immediately.
        breaker.record_failure(&key);
        breaker.record_failure(&key);
        assert_eq!(breaker.snapshot(&key), BreakerState::Open);
        assert!(breaker.check(&key).is_err());
    }

    #[test]
    fn keys_are_isolated() {
        let breaker = CircuitBreaker::new(CircuitBreakerConfig {
            failure_threshold: 1,
            cooldown: Duration::from_secs(60),
        });
        let a = ProviderModel::new("p", "a");
        let b = ProviderModel::new("p", "b");
        breaker.record_failure(&a);
        assert_eq!(breaker.snapshot(&a), BreakerState::Open);
        assert_eq!(breaker.snapshot(&b), BreakerState::Closed);
        assert!(breaker.check(&b).is_ok());
    }
}
