//! Typed image-generation provider port and the TokenHub/OpenRouter adapters.
//!
//! All provider traffic lives behind [`ImageProviderPort`]; the server only quotes and admits
//! jobs, and the worker dispatches and polls them through this port.

pub mod adapter;
pub mod model;
pub mod transport;

use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

pub use adapter::{
    AsyncPollParsed, ImageAdapterRequest, ImageProviderImage, ImageReference, ImageUsage,
    MAX_GENERATED_IMAGE_BYTES,
};
pub use model::{
    ImageAdapterKind, ImageCapabilities, ImageCatalogEntry, ImageCostTier,
    ImageGenerationRequestSpec, ImagePriceBasis, ImageQuote, ImageQuoteCalculation, ImageRateRow,
    ImageSettings, ImageSettingsPatch, QUOTE_TTL_SECONDS, RECONCILE_DEADLINE_SECONDS,
    SettingsValidationError, UnsupportedSetting, relative_cost_tiers, resolve_settings,
    valid_reference_handle, validate_and_quote,
};
pub use transport::{
    HttpImageProvider, ImageHttpRequest, ImageHttpResponse, ImageHttpTransport,
    ReqwestImageTransport,
};

pub const DEFAULT_TOKENHUB_BASE_URL: &str = "https://tokenhub-intl.tencentcloudmaas.com";
pub const DEFAULT_OPENROUTER_BASE_URL: &str = "https://openrouter.ai";

pub type BoxFuture<'a, T> = Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageProviderErrorKind {
    Timeout,
    Ambiguous,
    Connect,
    HttpStatus(u16),
    InvalidResponse,
    TooLarge,
    UnsupportedMedia,
    NotConfigured,
    InvalidRequest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageProviderError {
    pub kind: ImageProviderErrorKind,
    pub code: &'static str,
}

impl ImageProviderError {
    #[must_use]
    pub const fn timeout() -> Self {
        Self {
            kind: ImageProviderErrorKind::Timeout,
            code: "provider_timeout",
        }
    }

    #[must_use]
    pub const fn ambiguous() -> Self {
        Self {
            kind: ImageProviderErrorKind::Ambiguous,
            code: "provider_ambiguous",
        }
    }

    #[must_use]
    pub const fn connect() -> Self {
        Self {
            kind: ImageProviderErrorKind::Connect,
            code: "provider_unreachable",
        }
    }

    #[must_use]
    pub const fn http_status(status: u16) -> Self {
        Self {
            kind: ImageProviderErrorKind::HttpStatus(status),
            code: "provider_failed",
        }
    }

    #[must_use]
    pub const fn invalid_response(code: &'static str) -> Self {
        Self {
            kind: ImageProviderErrorKind::InvalidResponse,
            code,
        }
    }

    #[must_use]
    pub const fn too_large() -> Self {
        Self {
            kind: ImageProviderErrorKind::TooLarge,
            code: "provider_result_too_large",
        }
    }

    #[must_use]
    pub const fn unsupported_media() -> Self {
        Self {
            kind: ImageProviderErrorKind::UnsupportedMedia,
            code: "unsupported_media_type",
        }
    }

    #[must_use]
    pub const fn not_configured(code: &'static str) -> Self {
        Self {
            kind: ImageProviderErrorKind::NotConfigured,
            code,
        }
    }

    #[must_use]
    pub const fn invalid_request(code: &'static str) -> Self {
        Self {
            kind: ImageProviderErrorKind::InvalidRequest,
            code,
        }
    }

    /// A timeout or transport loss after dispatch may have been accepted by the provider.
    #[must_use]
    pub const fn is_ambiguous(&self) -> bool {
        matches!(
            self.kind,
            ImageProviderErrorKind::Timeout | ImageProviderErrorKind::Ambiguous
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageDispatchOutcome {
    Completed(ImageProviderImage),
    Submitted { task_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImagePollOutcome {
    Pending,
    Completed(ImageProviderImage),
    Failed { code: String },
}

/// The typed runtime port used by the worker and stubbed in tests.
pub trait ImageProviderPort: Send + Sync {
    fn dispatch<'a>(
        &'a self,
        request: &'a ImageAdapterRequest,
    ) -> BoxFuture<'a, Result<ImageDispatchOutcome, ImageProviderError>>;

    fn poll<'a>(
        &'a self,
        request: &'a ImageAdapterRequest,
        task_id: &'a str,
    ) -> BoxFuture<'a, Result<ImagePollOutcome, ImageProviderError>>;
}

/// Provider configuration assembled once at the composition root.
#[derive(Debug, Clone)]
pub struct ImageProviderConfig {
    pub tokenhub_base_url: Arc<str>,
    pub openrouter_base_url: Arc<str>,
    pub tokenhub_api_key: Option<Arc<str>>,
    pub openrouter_api_key: Option<Arc<str>>,
    pub request_timeout: std::time::Duration,
    pub connect_timeout: std::time::Duration,
}

impl Default for ImageProviderConfig {
    fn default() -> Self {
        Self {
            tokenhub_base_url: Arc::from(DEFAULT_TOKENHUB_BASE_URL),
            openrouter_base_url: Arc::from(DEFAULT_OPENROUTER_BASE_URL),
            tokenhub_api_key: None,
            openrouter_api_key: None,
            request_timeout: std::time::Duration::from_secs(120),
            connect_timeout: std::time::Duration::from_secs(10),
        }
    }
}

impl ImageProviderConfig {
    #[must_use]
    pub fn from_env() -> Self {
        let tokenhub_api_key = env_non_empty("TENCENT_KEY").map(Arc::<str>::from);
        let openrouter_api_key = env_non_empty("OPENROUTER_API_KEY").map(Arc::<str>::from);
        Self {
            tokenhub_api_key,
            openrouter_api_key,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_bases(
        mut self,
        tokenhub_base_url: impl Into<Arc<str>>,
        openrouter_base_url: impl Into<Arc<str>>,
    ) -> Self {
        self.tokenhub_base_url = tokenhub_base_url.into();
        self.openrouter_base_url = openrouter_base_url.into();
        self
    }
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// A serializable safe job error for API responses and durable rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageJobError {
    pub code: String,
    pub message: String,
}

impl ImageJobError {
    #[must_use]
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}
