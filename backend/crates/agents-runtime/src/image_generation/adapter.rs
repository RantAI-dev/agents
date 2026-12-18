//! Provider-specific request/response mapping.
//!
//! Field names differ per TokenHub model family and OpenRouter. Everything provider-specific stays
//! in this file and is pinned by the golden fixtures under `tests/golden`.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::ImageProviderError;
use super::model::{ImageAdapterKind, ImageSettings};

/// Largest accepted generated image. Matches the P0 chat upload cap (15 MiB).
pub const MAX_GENERATED_IMAGE_BYTES: usize = 15 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageAdapterRequest {
    pub catalog_key: String,
    pub provider_model: String,
    pub adapter: ImageAdapterKind,
    pub prompt: String,
    pub aspect_ratio: String,
    pub settings: ImageSettings,
    pub references: Vec<ImageReference>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageReference {
    pub mime: String,
    pub bytes: Vec<u8>,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageUsage {
    pub output_tokens: Option<u64>,
    pub images: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageProviderImage {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub usage: ImageUsage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedImageSource {
    Url(String),
    Bytes { bytes: Vec<u8>, mime: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedProviderResult {
    pub source: ParsedImageSource,
    pub usage: ImageUsage,
}

/// Builds the exact HTTP request body for a provider call.
#[must_use]
pub fn build_request_body(request: &ImageAdapterRequest) -> Value {
    match request.adapter {
        ImageAdapterKind::TokenhubSeedream => build_seedream(request),
        ImageAdapterKind::TokenhubHunyuan => build_hunyuan(request),
        ImageAdapterKind::TokenhubKling => build_kling(request),
        ImageAdapterKind::OpenrouterChatCompletions => build_openrouter(request),
    }
}

fn data_uri(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", STANDARD.encode(bytes))
}

fn build_seedream(request: &ImageAdapterRequest) -> Value {
    let mut body = json!({
        "model": request.provider_model,
        "prompt": request.prompt,
        "size": request.settings.size,
        "aspect_ratio": request.aspect_ratio,
        "background": request.settings.background,
        "response_format": "url",
        "watermark": false,
    });
    if let Some(seed) = request.settings.seed
        && let Some(object) = body.as_object_mut()
    {
        object.insert("seed".to_owned(), json!(seed));
    }
    if let Some(negative) = &request.settings.negative_prompt
        && let Some(object) = body.as_object_mut()
    {
        object.insert("negative_prompt".to_owned(), json!(negative));
    }
    if !request.references.is_empty()
        && let Some(object) = body.as_object_mut()
    {
        object.insert(
            "reference_images".to_owned(),
            json!(
                request
                    .references
                    .iter()
                    .map(|reference| data_uri(&reference.mime, &reference.bytes))
                    .collect::<Vec<_>>()
            ),
        );
    }
    body
}

fn build_hunyuan(request: &ImageAdapterRequest) -> Value {
    let mut body = json!({
        "model": request.provider_model,
        "prompt": request.prompt,
        "resolution": request.settings.size,
        "aspect_ratio": request.aspect_ratio,
        "background": request.settings.background,
        "logo_add": false,
    });
    if let Some(seed) = request.settings.seed
        && let Some(object) = body.as_object_mut()
    {
        object.insert("seed".to_owned(), json!(seed));
    }
    if let Some(negative) = &request.settings.negative_prompt
        && let Some(object) = body.as_object_mut()
    {
        object.insert("negative_prompt".to_owned(), json!(negative));
    }
    if !request.references.is_empty()
        && let Some(object) = body.as_object_mut()
    {
        object.insert(
            "reference_images".to_owned(),
            json!(
                request
                    .references
                    .iter()
                    .map(|reference| data_uri(&reference.mime, &reference.bytes))
                    .collect::<Vec<_>>()
            ),
        );
    }
    body
}

fn build_kling(request: &ImageAdapterRequest) -> Value {
    let mut body = json!({
        "model_name": request.provider_model,
        "prompt": request.prompt,
        "resolution": request.settings.size,
        "aspect_ratio": request.aspect_ratio,
    });
    if let Some(seed) = request.settings.seed
        && let Some(object) = body.as_object_mut()
    {
        object.insert("seed".to_owned(), json!(seed));
    }
    if let Some(negative) = &request.settings.negative_prompt
        && let Some(object) = body.as_object_mut()
    {
        object.insert("negative_prompt".to_owned(), json!(negative));
    }
    if !request.references.is_empty()
        && let Some(object) = body.as_object_mut()
    {
        object.insert(
            "reference_images".to_owned(),
            json!(
                request
                    .references
                    .iter()
                    .map(|reference| data_uri(&reference.mime, &reference.bytes))
                    .collect::<Vec<_>>()
            ),
        );
    }
    body
}

fn build_openrouter(request: &ImageAdapterRequest) -> Value {
    let mut content: Vec<Value> = Vec::with_capacity(request.references.len() + 1);
    content.push(json!({"type": "text", "text": request.prompt}));
    for reference in &request.references {
        content.push(json!({
            "type": "image_url",
            "image_url": {"url": data_uri(&reference.mime, &reference.bytes)}
        }));
    }
    let mut body = json!({
        "model": request.provider_model,
        "messages": [{"role": "user", "content": content}],
        "modalities": ["image", "text"],
        "image_config": {
            "aspect_ratio": request.aspect_ratio,
            "image_size": request.settings.size,
        },
        "background": request.settings.background,
    });
    if let Some(seed) = request.settings.seed
        && let Some(object) = body.as_object_mut()
    {
        object.insert("seed".to_owned(), json!(seed));
    }
    if let Some(negative) = &request.settings.negative_prompt
        && let Some(message) = body.get_mut("messages").and_then(Value::as_array_mut)
        && let Some(first) = message.first_mut()
        && let Some(parts) = first.get_mut("content").and_then(Value::as_array_mut)
        && let Some(parts_obj) = parts.first_mut()
        && let Some(text_part) = parts_obj.as_object_mut()
    {
        text_part.insert(
            "text".to_owned(),
            json!(format!("{}\nAvoid: {negative}", request.prompt)),
        );
    }
    body
}

#[must_use]
pub fn request_path(adapter: ImageAdapterKind, task_id: Option<&str>) -> String {
    match (adapter, task_id) {
        (ImageAdapterKind::TokenhubSeedream, _) => "/v1/images/generations".to_owned(),
        (ImageAdapterKind::TokenhubHunyuan, _) => "/v1/images/generations/hunyuan".to_owned(),
        (ImageAdapterKind::TokenhubKling, None) => "/v1/images/generations/tasks".to_owned(),
        (ImageAdapterKind::TokenhubKling, Some(task_id)) => {
            format!("/v1/images/generations/tasks/{task_id}")
        }
        (ImageAdapterKind::OpenrouterChatCompletions, _) => "/api/v1/chat/completions".to_owned(),
    }
}

/// Parses a synchronous TokenHub or OpenRouter response into a result source plus usage.
///
/// # Errors
/// Returns a safe provider error when the response shape or embedded image is invalid.
pub fn parse_sync_response(
    adapter: ImageAdapterKind,
    body: &[u8],
) -> Result<ParsedProviderResult, ImageProviderError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|_| ImageProviderError::invalid_response("invalid_json"))?;
    match adapter {
        ImageAdapterKind::TokenhubSeedream => parse_tokenhub_seedream(&value),
        ImageAdapterKind::TokenhubHunyuan => parse_tokenhub_hunyuan(&value),
        ImageAdapterKind::OpenrouterChatCompletions => parse_openrouter(&value),
        ImageAdapterKind::TokenhubKling => Err(ImageProviderError::invalid_response(
            "unexpected_async_adapter",
        )),
    }
}

fn parse_tokenhub_seedream(value: &Value) -> Result<ParsedProviderResult, ImageProviderError> {
    let first = value
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .ok_or_else(|| ImageProviderError::invalid_response("missing_image"))?;
    let images = value
        .pointer("/usage/generated_images")
        .and_then(Value::as_u64)
        .or_else(|| value.pointer("/usage/images").and_then(Value::as_u64))
        .unwrap_or(1);
    parse_tokenhub_image(first, images)
}

fn parse_tokenhub_hunyuan(value: &Value) -> Result<ParsedProviderResult, ImageProviderError> {
    let first = value
        .pointer("/result/images")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .ok_or_else(|| ImageProviderError::invalid_response("missing_image"))?;
    let images = value
        .pointer("/usage/images")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    parse_tokenhub_image(first, images)
}

fn parse_tokenhub_image(
    item: &Value,
    images: u64,
) -> Result<ParsedProviderResult, ImageProviderError> {
    if let Some(url) = item
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Ok(ParsedProviderResult {
            source: ParsedImageSource::Url(url.to_owned()),
            usage: ImageUsage {
                output_tokens: None,
                images: images.max(1),
            },
        });
    }
    if let Some(encoded) = item
        .get("b64_json")
        .or_else(|| item.get("base64"))
        .and_then(Value::as_str)
    {
        let decoded = decode_base64(encoded)?;
        let mime = item
            .get("mime_type")
            .or_else(|| item.get("mime"))
            .and_then(Value::as_str)
            .unwrap_or("image/png");
        validate_mime_and_size(mime, &decoded)?;
        return Ok(ParsedProviderResult {
            source: ParsedImageSource::Bytes {
                bytes: decoded,
                mime: mime.to_owned(),
            },
            usage: ImageUsage {
                output_tokens: None,
                images: images.max(1),
            },
        });
    }
    Err(ImageProviderError::invalid_response("missing_image_url"))
}

fn parse_openrouter(value: &Value) -> Result<ParsedProviderResult, ImageProviderError> {
    let message = value
        .pointer("/choices/0/message")
        .ok_or_else(|| ImageProviderError::invalid_response("missing_choice"))?;
    let mut encoded_sources: Vec<String> = Vec::new();
    if let Some(images) = message.get("images").and_then(Value::as_array) {
        for image in images {
            if let Some(url) = image
                .pointer("/image_url/url")
                .or_else(|| image.get("url"))
                .and_then(Value::as_str)
                .or_else(|| image.as_str())
            {
                encoded_sources.push(url.to_owned());
            }
        }
    }
    if let Some(parts) = message.get("content").and_then(Value::as_array) {
        for part in parts {
            if let Some(url) = part
                .pointer("/image_url/url")
                .or_else(|| part.get("url"))
                .or_else(|| part.get("data"))
                .and_then(Value::as_str)
            {
                encoded_sources.push(url.to_owned());
            }
        }
    } else if let Some(text) = message.get("content").and_then(Value::as_str)
        && text.starts_with("data:image/")
    {
        encoded_sources.push(text.to_owned());
    }
    let first = encoded_sources
        .first()
        .ok_or_else(|| ImageProviderError::invalid_response("missing_image"))?;
    let (mime, bytes) = decode_data_uri(first)?;
    validate_mime_and_size(&mime, &bytes)?;
    let output_tokens = value
        .pointer("/usage/output_tokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            value
                .pointer("/usage/completion_tokens")
                .and_then(Value::as_u64)
        })
        .or_else(|| {
            value
                .pointer("/usage/completion_tokens_details/image_tokens")
                .and_then(Value::as_u64)
        })
        .or_else(|| {
            value
                .pointer("/usage/output_tokens_details/image_tokens")
                .and_then(Value::as_u64)
        });
    Ok(ParsedProviderResult {
        source: ParsedImageSource::Bytes { bytes, mime },
        usage: ImageUsage {
            output_tokens,
            images: 1,
        },
    })
}

fn decode_data_uri(value: &str) -> Result<(String, Vec<u8>), ImageProviderError> {
    let Some(rest) = value.strip_prefix("data:") else {
        return Err(ImageProviderError::invalid_response("invalid_image_data"));
    };
    let Some((meta, encoded)) = rest.split_once(',') else {
        return Err(ImageProviderError::invalid_response("invalid_image_data"));
    };
    let mime = meta.split(';').next().unwrap_or("image/png").to_owned();
    if !meta
        .split(';')
        .any(|part| part.eq_ignore_ascii_case("base64"))
    {
        return Err(ImageProviderError::invalid_response("invalid_image_data"));
    }
    let bytes = decode_base64(encoded)?;
    Ok((mime, bytes))
}

fn decode_base64(value: &str) -> Result<Vec<u8>, ImageProviderError> {
    // Bound encoded size before allocation.
    let max_encoded = MAX_GENERATED_IMAGE_BYTES.saturating_mul(4) / 3 + 8;
    if value.len() > max_encoded {
        return Err(ImageProviderError::too_large());
    }
    let bytes = STANDARD
        .decode(value.trim())
        .map_err(|_| ImageProviderError::invalid_response("invalid_base64"))?;
    if bytes.len() > MAX_GENERATED_IMAGE_BYTES {
        return Err(ImageProviderError::too_large());
    }
    Ok(bytes)
}

/// Parses an asynchronous Kling submit response.
///
/// # Errors
/// Returns a safe provider error when no task id was returned.
pub fn parse_async_submit(body: &[u8]) -> Result<String, ImageProviderError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|_| ImageProviderError::invalid_response("invalid_json"))?;
    let code = value.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        return Err(ImageProviderError::invalid_response("provider_rejected"));
    }
    value
        .pointer("/data/task_id")
        .and_then(Value::as_str)
        .filter(|task| !task.is_empty() && task.len() <= 128)
        .map(ToOwned::to_owned)
        .ok_or_else(|| ImageProviderError::invalid_response("missing_task_id"))
}

/// Parses a Kling poll response and returns the parsed source (URL or bytes).
///
/// # Errors
/// Returns a safe provider error when the response is malformed.
pub fn parse_async_poll_source(body: &[u8]) -> Result<AsyncPollParsed, ImageProviderError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|_| ImageProviderError::invalid_response("invalid_json"))?;
    let code = value.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        return Ok(AsyncPollParsed::Failed);
    }
    let status = value
        .pointer("/data/task_status")
        .and_then(Value::as_str)
        .unwrap_or("processing")
        .to_ascii_lowercase();
    if matches!(status.as_str(), "failed" | "fail" | "error") {
        return Ok(AsyncPollParsed::Failed);
    }
    if status != "succeed" && status != "succeeded" && status != "completed" {
        return Ok(AsyncPollParsed::Pending);
    }
    let first = value
        .pointer("/data/task_result/images/0")
        .ok_or_else(|| ImageProviderError::invalid_response("missing_image"))?;
    let usage_images = value
        .pointer("/data/usage/images")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    let parsed = parse_tokenhub_image(first, usage_images)?;
    Ok(AsyncPollParsed::Completed(parsed))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsyncPollParsed {
    Pending,
    Completed(ParsedProviderResult),
    Failed,
}

/// Validates a downloaded image's MIME and size.
///
/// # Errors
/// Returns a safe provider error for unsupported media or an oversized body.
pub fn validate_mime_and_size(mime: &str, bytes: &[u8]) -> Result<(), ImageProviderError> {
    let lower = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    if !matches!(lower.as_str(), "image/png" | "image/jpeg" | "image/webp") {
        return Err(ImageProviderError::invalid_response(
            "unsupported_media_type",
        ));
    }
    if bytes.is_empty() {
        return Err(ImageProviderError::invalid_response("empty_image"));
    }
    if bytes.len() > MAX_GENERATED_IMAGE_BYTES {
        return Err(ImageProviderError::too_large());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_generation::model::ImageSettings;
    use serde_json::json;

    #[allow(clippy::too_many_arguments, reason = "test fixture builder")]
    fn request(
        adapter: ImageAdapterKind,
        key: &str,
        provider_model: &str,
        prompt: &str,
        aspect_ratio: &str,
        size: &str,
        seed: Option<i64>,
        negative_prompt: Option<&str>,
    ) -> ImageAdapterRequest {
        ImageAdapterRequest {
            catalog_key: key.to_owned(),
            provider_model: provider_model.to_owned(),
            adapter,
            prompt: prompt.to_owned(),
            aspect_ratio: aspect_ratio.to_owned(),
            settings: ImageSettings {
                size: size.to_owned(),
                background: "opaque".to_owned(),
                seed,
                negative_prompt: negative_prompt.map(ToOwned::to_owned),
            },
            references: Vec::new(),
        }
    }

    fn fixture(name: &str) -> Value {
        let raw = match name {
            "seedream" => {
                include_str!("../../tests/golden/image-generation-tokenhub-seedream-request.json")
            }
            "hunyuan" => {
                include_str!("../../tests/golden/image-generation-tokenhub-hunyuan-request.json")
            }
            "kling" => include_str!(
                "../../tests/golden/image-generation-tokenhub-kling-submit-request.json"
            ),
            "openrouter" => {
                include_str!("../../tests/golden/image-generation-openrouter-request.json")
            }
            _ => "{}",
        };
        serde_json::from_str(raw).unwrap_or(Value::Null)
    }

    #[test]
    fn tokenhub_seedream_request_matches_golden_fixture() {
        let req = request(
            ImageAdapterKind::TokenhubSeedream,
            "tokenhub/seedream-image-v5.5",
            "seedream-image-v5.5",
            "Abstract deep blue paper shapes with soft shadows. Leave the left half clear for live text. No text or logos.",
            "16:9",
            "2K",
            None,
            None,
        );
        assert_eq!(build_request_body(&req), fixture("seedream"));
    }

    #[test]
    fn tokenhub_hunyuan_request_matches_golden_fixture() {
        let req = request(
            ImageAdapterKind::TokenhubHunyuan,
            "tokenhub/hy-image-v3.5",
            "hy-image-v3.5",
            "Batik pattern logo plate with a transparent margin",
            "1:1",
            "2K",
            Some(42),
            Some("blur, watermark"),
        );
        assert_eq!(build_request_body(&req), fixture("hunyuan"));
    }

    #[test]
    fn tokenhub_kling_submit_request_matches_golden_fixture() {
        let req = request(
            ImageAdapterKind::TokenhubKling,
            "tokenhub/kling-image-v4",
            "kling-image-v4",
            "Photographic product shot on a sunlit wooden table",
            "16:9",
            "2K",
            Some(7),
            None,
        );
        assert_eq!(build_request_body(&req), fixture("kling"));
    }

    #[test]
    fn openrouter_request_matches_golden_fixture() {
        let req = request(
            ImageAdapterKind::OpenrouterChatCompletions,
            "openrouter/google/gemini-3.1-flash-image",
            "google/gemini-3.1-flash-image",
            "Editorial hero illustration of a knowledge workspace",
            "16:9",
            "2K",
            None,
            None,
        );
        assert_eq!(build_request_body(&req), fixture("openrouter"));
    }

    #[test]
    fn provider_responses_decode_url_base64_and_usage() {
        let seedream =
            br#"{"data":[{"url":"https://cdn.example/image.png"}],"usage":{"generated_images":1}}"#;
        let parsed = parse_sync_response(ImageAdapterKind::TokenhubSeedream, seedream).unwrap_or(
            ParsedProviderResult {
                source: ParsedImageSource::Bytes {
                    bytes: Vec::new(),
                    mime: String::new(),
                },
                usage: ImageUsage {
                    output_tokens: None,
                    images: 0,
                },
            },
        );
        assert_eq!(
            parsed.source,
            ParsedImageSource::Url("https://cdn.example/image.png".to_owned())
        );
        let hunyuan =
            br#"{"result":{"images":[{"url":"https://cdn.example/h.png"}]},"usage":{"images":1}}"#;
        let parsed = parse_sync_response(ImageAdapterKind::TokenhubHunyuan, hunyuan).unwrap_or(
            ParsedProviderResult {
                source: ParsedImageSource::Bytes {
                    bytes: Vec::new(),
                    mime: String::new(),
                },
                usage: ImageUsage {
                    output_tokens: None,
                    images: 0,
                },
            },
        );
        assert_eq!(
            parsed.source,
            ParsedImageSource::Url("https://cdn.example/h.png".to_owned())
        );
        let openrouter = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "images": [{"type":"image_url","image_url":{"url":"data:image/png;base64,aGVsbG8="}}],
                    "content": []
                }
            }],
            "usage": {"output_tokens": 128}
        });
        let parsed = parse_sync_response(
            ImageAdapterKind::OpenrouterChatCompletions,
            &serde_json::to_vec(&openrouter).unwrap_or_default(),
        )
        .unwrap_or(ParsedProviderResult {
            source: ParsedImageSource::Bytes {
                bytes: Vec::new(),
                mime: String::new(),
            },
            usage: ImageUsage {
                output_tokens: None,
                images: 0,
            },
        });
        assert!(
            matches!(parsed.source, ParsedImageSource::Bytes { ref bytes, .. } if bytes == b"hello")
        );
        assert_eq!(parsed.usage.output_tokens, Some(128));
    }

    #[test]
    fn kling_poll_decodes_task_status_and_source() {
        let pending = br#"{"code":0,"data":{"task_id":"t1","task_status":"processing"}}"#;
        assert_eq!(
            parse_async_poll_source(pending).unwrap_or(AsyncPollParsed::Failed),
            AsyncPollParsed::Pending
        );
        let done = br#"{"code":0,"data":{"task_id":"t1","task_status":"succeed","task_result":{"images":[{"url":"https://cdn.example/k.png"}]},"usage":{"images":1}}}"#;
        let parsed = parse_async_poll_source(done).unwrap_or(AsyncPollParsed::Failed);
        assert!(matches!(parsed, AsyncPollParsed::Completed(_)));
        if let AsyncPollParsed::Completed(result) = parsed {
            assert_eq!(
                result.source,
                ParsedImageSource::Url("https://cdn.example/k.png".to_owned())
            );
            assert_eq!(result.usage.images, 1);
        }
    }

    #[test]
    fn path_mapping_covers_async_poll_and_sync_families() {
        assert_eq!(
            request_path(ImageAdapterKind::TokenhubSeedream, None),
            "/v1/images/generations"
        );
        assert_eq!(
            request_path(ImageAdapterKind::TokenhubHunyuan, None),
            "/v1/images/generations/hunyuan"
        );
        assert_eq!(
            request_path(ImageAdapterKind::TokenhubKling, None),
            "/v1/images/generations/tasks"
        );
        assert_eq!(
            request_path(ImageAdapterKind::TokenhubKling, Some("task-1")),
            "/v1/images/generations/tasks/task-1"
        );
        assert_eq!(
            request_path(ImageAdapterKind::OpenrouterChatCompletions, None),
            "/api/v1/chat/completions"
        );
    }
}
