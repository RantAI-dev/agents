//! The decision-model catalog behind Admin → AI policy → Agent routing
//! (`docs/design/decision-engine.md` §5.1).
//!
//! The owner asked for the decision *model* to be selectable, not only the backend. Every model on
//! OpenRouter's Decisions API takes the same request and answers in the same shape, so what an admin
//! picks is a model id: `GET /v1/admin/ai-policy/decision-models` lists them, and
//! `PATCH /v1/admin/ai-policy` accepts one of them.
//!
//! Three rules keep that simple and honest:
//!
//! 1. **The key never leaves the server, but the catalog needs no key.** OpenRouter's model list is
//!    public, so it is fetched through the same egress-pinned client as every other outbound call.
//! 2. **One fetch per hour.** The list changes rarely and an admin page can be opened often, so the
//!    result is cached in memory. A failed refresh serves the cached list rather than an error.
//! 3. **A catalog that cannot be read does not block a save.** With no cache and no reachable
//!    catalog, only the platform default — or the id already stored — is accepted, which is the one
//!    value that is certainly real.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use agents_egress::{EgressPolicy, build_pinned_client};
use agents_llm::bounded_body::{BoundedBody, read_bounded};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use crate::AppState;

/// How long a fetched catalog is trusted. Long enough that an admin page cannot stampede OpenRouter,
/// short enough that a newly released model shows up the same working day.
pub const CATALOG_TTL: Duration = Duration::from_secs(3600);

/// How long one catalog fetch may take. It runs on an admin request, never on a chat turn.
const CATALOG_TIMEOUT: Duration = Duration::from_secs(5);

/// The largest catalog body read. The live catalog is ~50 models, so four MiB leaves generous room
/// for a provider that adds detail while refusing an endless stream.
const MAX_CATALOG_BODY: usize = 4 * 1024 * 1024;

/// One model an admin can pick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionModelOption {
    /// The id the request's `model` field carries, e.g. `~typesafe/jev-latest`.
    pub id: String,
    /// The provider's display name.
    pub name: String,
    /// Input price per million tokens, in US dollars: decision models bill input only. Spelled out
    /// because `camelCase` would render it `promptPricePerMtok`, which is not a unit anyone reads.
    #[serde(rename = "promptPricePerMTok")]
    pub prompt_price_per_mtok: f64,
    /// True when the model costs nothing to call.
    pub free: bool,
}

impl DecisionModelOption {
    /// A model with no known price, for the configured default when the catalog cannot be read.
    fn unpriced(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            name: id.to_owned(),
            prompt_price_per_mtok: 0.0,
            free: false,
        }
    }
}

/// In-memory catalog cache. Empty until the admin surface asks, so a deployment that never opens the
/// page never calls the catalog at all.
#[derive(Debug, Default)]
pub struct DecisionModelCatalog {
    cached: Mutex<Option<Cached>>,
}

impl DecisionModelCatalog {
    fn get(&self) -> Option<Vec<DecisionModelOption>> {
        self.cached
            .lock()
            .ok()
            .and_then(|cached| cached.as_ref().map(|cached| cached.models.clone()))
            .filter(|models| !models.is_empty())
    }

    fn fresh(&self) -> Option<Vec<DecisionModelOption>> {
        let cached = self.cached.lock().ok()?;
        let cached = cached.as_ref()?;
        (cached.at.elapsed() < CATALOG_TTL && !cached.models.is_empty())
            .then(|| cached.models.clone())
    }

    fn store(&self, models: Vec<DecisionModelOption>) {
        if let Ok(mut cached) = self.cached.lock() {
            *cached = Some(Cached {
                at: Instant::now(),
                models,
            });
        }
    }
}

#[derive(Debug)]
struct Cached {
    at: Instant,
    models: Vec<DecisionModelOption>,
}

/// What the admin surface reports, and what the PATCH validator checks a choice against.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CatalogListing {
    /// The models an admin may choose from. Never empty when a decision model is configured.
    pub models: Vec<DecisionModelOption>,
    /// True when `models` is the provider's own list (live or cached) rather than a stand-in for a
    /// catalog that could not be read. Only an authoritative list can reject a model id.
    pub authoritative: bool,
}

/// Reads the catalog: the cache while it is fresh, otherwise the provider, and the cache again when
/// the provider cannot be reached.
pub(crate) async fn catalog(state: &AppState) -> CatalogListing {
    let Some(platform) = state.decision_model.as_deref() else {
        return CatalogListing {
            models: Vec::new(),
            authoritative: true,
        };
    };
    let Some(url) = platform.catalog_url.as_deref() else {
        // A native single-model endpoint lists nothing, so the configured model is the whole list.
        return CatalogListing {
            models: vec![DecisionModelOption::unpriced(&platform.model)],
            authoritative: true,
        };
    };
    if let Some(models) = state.decision_model_catalog.fresh() {
        return CatalogListing {
            models,
            authoritative: true,
        };
    }
    match fetch(url).await {
        Ok(models) if !models.is_empty() => {
            state.decision_model_catalog.store(models.clone());
            CatalogListing {
                models,
                authoritative: true,
            }
        }
        Ok(_) | Err(()) => {
            if let Some(models) = state.decision_model_catalog.get() {
                // A stale list names real models, so it is still a safe thing to validate against.
                return CatalogListing {
                    models,
                    authoritative: true,
                };
            }
            CatalogListing {
                models: vec![DecisionModelOption::unpriced(&platform.model)],
                authoritative: false,
            }
        }
    }
}

/// One catalog read, through the pinned client. `Err(())` covers every failure: the caller only
/// needs to know whether it has a list.
async fn fetch(url: &str) -> Result<Vec<DecisionModelOption>, ()> {
    let loopback = agents_llm::decision_model::is_loopback_url(url);
    let client = if loopback {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CATALOG_TIMEOUT)
            .build()
            .map_err(|_| ())?
    } else {
        let policy = EgressPolicy {
            request_timeout: CATALOG_TIMEOUT,
            connect_timeout: CATALOG_TIMEOUT,
            ..EgressPolicy::default()
        };
        build_pinned_client(url, &policy)
            .await
            .map(|(client, _url)| client)
            .map_err(|_| ())?
    };
    let deadline = tokio::time::Instant::now() + CATALOG_TIMEOUT;
    let response = tokio::time::timeout_at(deadline, client.get(url).send())
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
    if !response.status().is_success() {
        tracing::warn!(
            status = response.status().as_u16(),
            "model catalog rejected the request"
        );
        return Err(());
    }
    let body =
        match tokio::time::timeout_at(deadline, read_bounded(response, MAX_CATALOG_BODY)).await {
            Ok(Ok(BoundedBody::Complete(body))) => body,
            Ok(Ok(BoundedBody::Truncated(_))) => {
                tracing::warn!(
                    limit = MAX_CATALOG_BODY,
                    "model catalog body exceeded the limit"
                );
                return Err(());
            }
            Ok(Err(_)) | Err(_) => return Err(()),
        };
    let text = String::from_utf8_lossy(&body);
    let value: Value = serde_json::from_str(&text).map_err(|_| {
        tracing::warn!(
            bytes = body.len(),
            "model catalog returned no parseable JSON"
        );
    })?;
    let models = parse_models(&value);
    if models.is_empty() {
        return Err(());
    }
    tracing::info!(models = models.len(), "decision-model catalog refreshed");
    Ok(models)
}

/// `{"data": [{"id", "name", "pricing": {"prompt"}}]}`. The price is US dollars per input token, so
/// a million tokens is what an admin can compare against.
fn parse_models(value: &Value) -> Vec<DecisionModelOption> {
    let Some(entries) = value.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut models: Vec<DecisionModelOption> = entries
        .iter()
        .filter_map(|entry| {
            let id = entry.get("id").and_then(Value::as_str)?.trim();
            if id.is_empty() {
                return None;
            }
            let name = entry
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| id.to_owned());
            let per_token = entry
                .get("pricing")
                .and_then(|pricing| pricing.get("prompt"))
                .and_then(|prompt| prompt.as_str())
                .and_then(|prompt| prompt.trim().parse::<f64>().ok())
                .or_else(|| {
                    entry
                        .get("pricing")
                        .and_then(|pricing| pricing.get("prompt"))
                        .and_then(Value::as_f64)
                })
                .unwrap_or(0.0);
            let per_mtok = if per_token.is_finite() && per_token > 0.0 {
                per_token * 1_000_000.0
            } else {
                0.0
            };
            Some(DecisionModelOption {
                id: id.to_owned(),
                name,
                prompt_price_per_mtok: (per_mtok * 1_000_000.0).round() / 1_000_000.0,
                free: per_mtok == 0.0,
            })
        })
        .collect();
    models.sort_by(|left, right| left.id.cmp(&right.id));
    models.dedup_by(|left, right| left.id == right.id);
    models
}

/// Whether a tenant may save this model id.
///
/// A listed id is always allowed. So is the value already stored, so an admin can re-save a policy
/// whose model was withdrawn without editing it by hand. When the catalog could not be read at all,
/// only those two and the platform default are accepted: nothing else can be shown to be real.
pub(crate) fn accepts(
    listing: &CatalogListing,
    platform_default: Option<&str>,
    chosen: &str,
    stored: Option<&str>,
) -> bool {
    let chosen = chosen.trim();
    if chosen.is_empty() {
        return false;
    }
    if listing.models.iter().any(|model| model.id == chosen) {
        return true;
    }
    if stored.is_some_and(|stored| stored.trim() == chosen) {
        return true;
    }
    platform_default.is_some_and(|model| model.trim() == chosen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// One loopback catalog response. `fetch` treats a loopback URL as a stub and skips pinning.
    async fn spawn_catalog_stub(body: String) -> std::io::Result<String> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut buf = [0_u8; 4096];
            let _ = stream.read(&mut buf).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.flush().await;
        });
        Ok(format!("http://{addr}/api/v1/models"))
    }

    #[tokio::test]
    async fn a_small_catalog_is_read_through_the_loopback_client()
    -> Result<(), Box<dyn std::error::Error>> {
        let body = json!({"data": [
            {"id": "~typesafe/jev-latest", "name": "TypeSafe: Jev", "pricing": {"prompt": "0.000042"}}
        ]})
        .to_string();
        let url = spawn_catalog_stub(body).await?;
        let models = fetch(&url).await.map_err(|()| "catalog fetch failed")?;
        assert_eq!(models.len(), 1);
        assert_eq!(
            models.first().map(|model| model.id.as_str()),
            Some("~typesafe/jev-latest")
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_oversized_catalog_body_is_refused() -> Result<(), Box<dyn std::error::Error>> {
        let name = "n".repeat(MAX_CATALOG_BODY);
        let body = json!({"data": [
            {"id": "big/model", "name": name, "pricing": {"prompt": "0"}}
        ]})
        .to_string();
        assert!(body.len() > MAX_CATALOG_BODY);
        let url = spawn_catalog_stub(body).await?;
        assert!(fetch(&url).await.is_err());
        Ok(())
    }

    #[test]
    fn the_catalog_reads_ids_names_and_a_per_million_price() {
        let models = parse_models(&json!({"data": [
            {"id": "~typesafe/jev-latest", "name": "TypeSafe: Jev", "pricing": {"prompt": "0.000042"}},
            {"id": "cloudflare/clef-flash", "name": "Clef Flash", "pricing": {"prompt": "0"}},
            {"id": "", "name": "no id"},
            {"name": "no id at all"}
        ]}));
        assert_eq!(models.len(), 2);
        let jev = models
            .iter()
            .find(|model| model.id == "~typesafe/jev-latest");
        assert_eq!(jev.map(|model| model.name.as_str()), Some("TypeSafe: Jev"));
        assert_eq!(jev.map(|model| model.prompt_price_per_mtok), Some(42.0));
        assert_eq!(jev.map(|model| model.free), Some(false));
        let clef = models
            .iter()
            .find(|model| model.id == "cloudflare/clef-flash");
        assert_eq!(clef.map(|model| model.free), Some(true));
    }

    #[test]
    fn a_body_that_is_not_a_catalog_is_empty_never_a_lie() {
        assert!(parse_models(&json!({})).is_empty());
        assert!(parse_models(&json!({"data": "nope"})).is_empty());
        assert!(parse_models(&json!({"data": []})).is_empty());
    }

    #[test]
    fn duplicates_collapse_to_one_option_and_the_order_is_stable() {
        let models = parse_models(&json!({"data": [
            {"id": "b/model"},
            {"id": "a/model"},
            {"id": "b/model", "name": "again"}
        ]}));
        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a/model", "b/model"]
        );
    }

    #[test]
    fn only_a_listed_default_or_stored_model_is_accepted() {
        let listing = CatalogListing {
            models: vec![
                DecisionModelOption::unpriced("~typesafe/jev-latest"),
                DecisionModelOption::unpriced("google/gemini-decision-1"),
            ],
            authoritative: true,
        };
        assert!(accepts(&listing, None, "google/gemini-decision-1", None));
        assert!(!accepts(&listing, None, "made/up-model", None));
        // Re-saving a policy whose model was withdrawn is allowed, so a catalog change cannot lock
        // an admin out of their own settings page.
        assert!(accepts(
            &listing,
            None,
            "withdrawn/model",
            Some("withdrawn/model")
        ));
        // The platform default is always a real id.
        assert!(accepts(
            &CatalogListing {
                models: Vec::new(),
                authoritative: false,
            },
            Some("~typesafe/jev-latest"),
            "~typesafe/jev-latest",
            None
        ));
        assert!(!accepts(
            &CatalogListing {
                models: Vec::new(),
                authoritative: false,
            },
            Some("~typesafe/jev-latest"),
            "made/up-model",
            None
        ));
        assert!(!accepts(&listing, None, "  ", None));
    }
}
