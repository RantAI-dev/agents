//! Bounded outbound HTTP for the image-generation adapters.
//!
//! Public provider and CDN URLs go through `agents-egress` DNS pinning with redirects disabled,
//! connect/request timeouts and a hard response-byte cap. Loopback is only used by explicit test
//! stubs; production configuration always uses the public base URLs.

use std::sync::Arc;
use std::time::Duration;

use agents_egress::{EgressPolicy, build_pinned_client};
use serde_json::Value;
use url::Url;

use super::adapter::{
    ImageAdapterRequest, ImageProviderImage, MAX_GENERATED_IMAGE_BYTES, ParsedImageSource,
    build_request_body, parse_async_poll_source, parse_async_submit, parse_sync_response,
    request_path, validate_mime_and_size,
};
use super::model::ImageAdapterKind;
use super::{
    BoxFuture, ImageDispatchOutcome, ImagePollOutcome, ImageProviderConfig, ImageProviderError,
    ImageProviderPort,
};

/// Largest JSON API response accepted, enough for a 15 MiB image encoded as base64.
const MAX_JSON_RESPONSE_BYTES: usize = MAX_GENERATED_IMAGE_BYTES * 4 / 3 + 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageHttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub expect_image: bool,
    pub max_response_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageHttpResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

/// One HTTP exchange. Tests implement this trait with recorded in-memory responses.
pub trait ImageHttpTransport: Send + Sync {
    fn send<'a>(
        &'a self,
        request: ImageHttpRequest,
    ) -> BoxFuture<'a, Result<ImageHttpResponse, ImageProviderError>>;
}

#[derive(Debug, Clone)]
pub struct ReqwestImageTransport {
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
}

impl Default for ReqwestImageTransport {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(120),
        }
    }
}

impl ReqwestImageTransport {
    async fn send_blocking(
        &self,
        request: ImageHttpRequest,
    ) -> Result<ImageHttpResponse, ImageProviderError> {
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|_| ImageProviderError::invalid_request("invalid_method"))?;
        if !matches!(method, reqwest::Method::GET | reqwest::Method::POST) {
            return Err(ImageProviderError::invalid_request("invalid_method"));
        }
        let parsed = Url::parse(&request.url)
            .map_err(|_| ImageProviderError::invalid_request("invalid_url"))?;
        let policy = EgressPolicy {
            allow_http: false,
            connect_timeout: self.connect_timeout,
            request_timeout: self.request_timeout,
        };
        let (client, _) =
            build_pinned_client(&request.url, &policy)
                .await
                .map_err(|err| match err {
                    agents_egress::EgressError::DnsFailed => ImageProviderError::connect(),
                    agents_egress::EgressError::HttpClient => ImageProviderError::connect(),
                    agents_egress::EgressError::BlockedAddress
                    | agents_egress::EgressError::UnsupportedScheme
                    | agents_egress::EgressError::InvalidUrl
                    | agents_egress::EgressError::MissingHost => {
                        ImageProviderError::invalid_request("url_blocked")
                    }
                })?;
        let mut builder = client.request(method, parsed);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = request.body {
            builder = builder.body(body);
        }
        let mut response = builder.send().await.map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if let Some(length) = response.content_length()
            && length > request.max_response_bytes as u64
        {
            return Err(ImageProviderError::too_large());
        }
        let mut body: Vec<u8> = Vec::new();
        loop {
            let chunk = response.chunk().await.map_err(map_reqwest_error)?;
            let Some(chunk) = chunk else {
                break;
            };
            if body.len().saturating_add(chunk.len()) > request.max_response_bytes {
                return Err(ImageProviderError::too_large());
            }
            body.extend_from_slice(&chunk);
        }
        if request.expect_image {
            let mime = content_type
                .as_deref()
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/webp") {
                return Err(ImageProviderError::unsupported_media());
            }
        }
        Ok(ImageHttpResponse {
            status,
            content_type,
            body,
        })
    }
}

fn map_reqwest_error(err: reqwest::Error) -> ImageProviderError {
    if err.is_timeout() {
        ImageProviderError::timeout()
    } else if err.is_connect() {
        ImageProviderError::connect()
    } else {
        ImageProviderError::ambiguous()
    }
}

impl ImageHttpTransport for ReqwestImageTransport {
    fn send<'a>(
        &'a self,
        request: ImageHttpRequest,
    ) -> BoxFuture<'a, Result<ImageHttpResponse, ImageProviderError>> {
        Box::pin(self.send_blocking(request))
    }
}

#[derive(Clone)]
pub struct HttpImageProvider {
    pub transport: Arc<dyn ImageHttpTransport>,
    pub config: ImageProviderConfig,
}

impl HttpImageProvider {
    #[must_use]
    pub fn new(transport: Arc<dyn ImageHttpTransport>, config: ImageProviderConfig) -> Self {
        Self { transport, config }
    }

    #[must_use]
    pub fn from_env(transport: Arc<dyn ImageHttpTransport>) -> Self {
        Self::new(transport, ImageProviderConfig::from_env())
    }

    fn base_url(&self, adapter: ImageAdapterKind) -> &str {
        match adapter {
            ImageAdapterKind::OpenrouterChatCompletions => &self.config.openrouter_base_url,
            _ => &self.config.tokenhub_base_url,
        }
    }

    fn api_key(&self, adapter: ImageAdapterKind) -> Result<&str, ImageProviderError> {
        let key = match adapter {
            ImageAdapterKind::OpenrouterChatCompletions => {
                self.config.openrouter_api_key.as_deref()
            }
            _ => self.config.tokenhub_api_key.as_deref(),
        };
        key.filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ImageProviderError::not_configured("provider_not_configured"))
    }

    fn api_request(
        &self,
        request: &ImageAdapterRequest,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<ImageHttpRequest, ImageProviderError> {
        let key = self.api_key(request.adapter)?;
        let url = format!(
            "{}{}",
            self.base_url(request.adapter).trim_end_matches('/'),
            path
        );
        let mut headers = vec![
            ("Authorization".to_owned(), format!("Bearer {key}")),
            ("Accept".to_owned(), "application/json".to_owned()),
        ];
        let bytes = if let Some(body) = body {
            headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
            Some(
                serde_json::to_vec(&body)
                    .map_err(|_| ImageProviderError::invalid_request("invalid_request"))?,
            )
        } else {
            None
        };
        Ok(ImageHttpRequest {
            method: method.to_owned(),
            url,
            headers,
            body: bytes,
            expect_image: false,
            max_response_bytes: MAX_JSON_RESPONSE_BYTES,
        })
    }

    async fn download_once(&self, url: &str) -> Result<ImageProviderImage, ImageProviderError> {
        let parsed = Url::parse(url)
            .map_err(|_| ImageProviderError::invalid_response("invalid_result_url"))?;
        if parsed.scheme() != "https" {
            return Err(ImageProviderError::invalid_response("invalid_result_url"));
        }
        let response = self
            .transport
            .send(ImageHttpRequest {
                method: "GET".to_owned(),
                url: url.to_owned(),
                headers: Vec::new(),
                body: None,
                expect_image: true,
                max_response_bytes: MAX_GENERATED_IMAGE_BYTES,
            })
            .await?;
        if response.status == 408 || response.status == 504 {
            return Err(ImageProviderError::timeout());
        }
        if !(200..300).contains(&response.status) {
            return Err(ImageProviderError::http_status(response.status));
        }
        let mime = response
            .content_type
            .as_deref()
            .unwrap_or("image/png")
            .split(';')
            .next()
            .unwrap_or("image/png")
            .trim()
            .to_ascii_lowercase();
        validate_mime_and_size(&mime, &response.body)?;
        Ok(ImageProviderImage {
            bytes: response.body,
            mime,
            usage: super::adapter::ImageUsage {
                output_tokens: None,
                images: 1,
            },
        })
    }

    async fn materialize(
        &self,
        source: ParsedImageSource,
        usage: super::adapter::ImageUsage,
    ) -> Result<ImageProviderImage, ImageProviderError> {
        match source {
            ParsedImageSource::Bytes { bytes, mime } => {
                validate_mime_and_size(&mime, &bytes)?;
                Ok(ImageProviderImage { bytes, mime, usage })
            }
            ParsedImageSource::Url(url) => {
                let mut image = self.download_once(&url).await?;
                image.usage = usage;
                Ok(image)
            }
        }
    }

    async fn dispatch_blocking(
        &self,
        request: &ImageAdapterRequest,
    ) -> Result<ImageDispatchOutcome, ImageProviderError> {
        let body = build_request_body(request);
        if request.adapter.is_async() {
            let http = self.api_request(
                request,
                "POST",
                &request_path(request.adapter, None),
                Some(body),
            )?;
            let response = self.transport.send(http).await?;
            check_api_response(&response)?;
            let task_id = parse_async_submit(&response.body)?;
            return Ok(ImageDispatchOutcome::Submitted { task_id });
        }
        let path = request_path(request.adapter, None);
        let http = self.api_request(request, "POST", &path, Some(body))?;
        let response = self.transport.send(http).await?;
        check_api_response(&response)?;
        let parsed = parse_sync_response(request.adapter, &response.body)?;
        let image = self.materialize(parsed.source, parsed.usage).await?;
        Ok(ImageDispatchOutcome::Completed(image))
    }

    async fn poll_blocking(
        &self,
        request: &ImageAdapterRequest,
        task_id: &str,
    ) -> Result<ImagePollOutcome, ImageProviderError> {
        let path = request_path(request.adapter, Some(task_id));
        let http = self.api_request(request, "GET", &path, None)?;
        let response = self.transport.send(http).await?;
        check_api_response(&response)?;
        match parse_async_poll_source(&response.body)? {
            super::adapter::AsyncPollParsed::Pending => Ok(ImagePollOutcome::Pending),
            super::adapter::AsyncPollParsed::Failed => Ok(ImagePollOutcome::Failed {
                code: "provider_failed".to_owned(),
            }),
            super::adapter::AsyncPollParsed::Completed(parsed) => {
                let image = self.materialize(parsed.source, parsed.usage).await?;
                Ok(ImagePollOutcome::Completed(image))
            }
        }
    }
}

fn check_api_response(response: &ImageHttpResponse) -> Result<(), ImageProviderError> {
    if response.status == 408 || response.status == 504 {
        return Err(ImageProviderError::timeout());
    }
    if !(200..300).contains(&response.status) {
        return Err(ImageProviderError::http_status(response.status));
    }
    let mime = response
        .content_type
        .as_deref()
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime != "application/json" && !mime.ends_with("+json") {
        return Err(ImageProviderError::invalid_response(
            "unexpected_content_type",
        ));
    }
    Ok(())
}

impl ImageProviderPort for HttpImageProvider {
    fn dispatch<'a>(
        &'a self,
        request: &'a ImageAdapterRequest,
    ) -> BoxFuture<'a, Result<ImageDispatchOutcome, ImageProviderError>> {
        Box::pin(self.dispatch_blocking(request))
    }

    fn poll<'a>(
        &'a self,
        request: &'a ImageAdapterRequest,
        task_id: &'a str,
    ) -> BoxFuture<'a, Result<ImagePollOutcome, ImageProviderError>> {
        Box::pin(self.poll_blocking(request, task_id))
    }
}
