//! S3-compatible object storage (AWS SigV4 for RustFS, MinIO, Cloudflare R2, AWS S3)
//! with a local filesystem fallback for tests and unconfigured local runs.
//!
//! `agents-server` writes and reads through it; `agents-worker` deletes through it. Object keys end
//! in a person's file name, so nothing in this crate logs a key, a request URL or an upstream body.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agents_kernel::{ApiError, ErrorCode};
use chrono::Utc;
use hmac::{Hmac, Mac};
use reqwest::Method;
use sha2::{Digest, Sha256};
use tokio::sync::OnceCell;
use tracing::warn;
use url::Url;

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct S3Config {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
}

struct S3Backend {
    cfg: S3Config,
    client: reqwest::Client,
    bucket_ready: OnceCell<()>,
}

#[derive(Clone)]
enum StoreInner {
    S3(Arc<S3Backend>),
    Local(Arc<PathBuf>),
}

#[derive(Clone)]
pub struct ObjectStore {
    inner: StoreInner,
}

impl Default for ObjectStore {
    fn default() -> Self {
        Self::local(std::env::temp_dir().join("rantai-agents-blobs"))
    }
}

impl ObjectStore {
    #[must_use]
    pub fn local(dir: impl Into<PathBuf>) -> Self {
        Self {
            inner: StoreInner::Local(Arc::new(dir.into())),
        }
    }

    /// Creates an S3-compatible object store using path-style requests and AWS SigV4.
    pub fn s3(cfg: S3Config) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|err| format!("failed to build S3 HTTP client: {err}"))?;
        Ok(Self {
            inner: StoreInner::S3(Arc::new(S3Backend {
                cfg,
                client,
                bucket_ready: OnceCell::new(),
            })),
        })
    }

    /// Reads `S3_ENDPOINT` / `S3_BUCKET` / `S3_REGION` / `S3_ACCESS_KEY_ID` / `S3_SECRET_ACCESS_KEY`
    /// from the environment, falling back to `RANTAI_STORAGE_DIR` (or temp dir) when `S3_ENDPOINT`
    /// is unset.
    pub fn from_env() -> Result<Self, String> {
        let endpoint = std::env::var("S3_ENDPOINT")
            .ok()
            .filter(|s| !s.trim().is_empty());
        if let Some(endpoint) = endpoint {
            let bucket = std::env::var("S3_BUCKET")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "rantai-agents".to_owned());
            let region = std::env::var("S3_REGION")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "us-east-1".to_owned());
            let access_key = std::env::var("S3_ACCESS_KEY_ID")
                .map_err(|_| "S3_ACCESS_KEY_ID must be set when S3_ENDPOINT is configured")?;
            let secret_key = std::env::var("S3_SECRET_ACCESS_KEY")
                .map_err(|_| "S3_SECRET_ACCESS_KEY must be set when S3_ENDPOINT is configured")?;
            return Self::s3(S3Config {
                endpoint: endpoint.trim_end_matches('/').to_owned(),
                bucket,
                region,
                access_key,
                secret_key,
            });
        }
        let dir = std::env::var("RANTAI_STORAGE_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("rantai-agents-blobs"));
        Ok(Self::local(dir))
    }

    /// As [`Self::from_env`], but refuses the temp-directory fallback. A process that did not write
    /// the objects must not guess where they are.
    pub fn from_env_explicit() -> Result<Self, String> {
        let is_set = |name| std::env::var(name).is_ok_and(|value| !value.trim().is_empty());
        if !is_set("S3_ENDPOINT") && !is_set("RANTAI_STORAGE_DIR") {
            return Err(
                "set S3_ENDPOINT or RANTAI_STORAGE_DIR to the API server's value".to_owned(),
            );
        }
        Self::from_env()
    }

    pub async fn put(&self, key: &str, bytes: &[u8], content_type: &str) -> Result<(), ApiError> {
        let clean = sanitize_key(key)?;
        match &self.inner {
            StoreInner::S3(backend) => {
                backend.ensure_bucket().await?;
                backend
                    .signed_request(
                        Method::PUT,
                        &format!("/{}/{clean}", backend.cfg.bucket),
                        bytes,
                        Some(content_type),
                    )
                    .await
                    .map(|_| ())
            }
            StoreInner::Local(root) => {
                let path = local_path(root, &clean)?;
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent)
                        .await
                        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
                }
                tokio::fs::write(&path, bytes)
                    .await
                    .map_err(|_| ApiError::new(ErrorCode::Internal))
            }
        }
    }

    /// True when an object exists at `key` (HEAD/null after a clean key check).
    ///
    /// # Errors
    /// Returns a storage error when reachability cannot be established.
    pub async fn exists(&self, key: &str) -> Result<bool, ApiError> {
        let clean = sanitize_key(key)?;
        match &self.inner {
            StoreInner::S3(backend) => {
                let path = format!("/{}/{clean}", backend.cfg.bucket);
                match backend.signed_request(Method::HEAD, &path, &[], None).await {
                    Ok(_) => Ok(true),
                    Err(err) if err.code == ErrorCode::NotFound => Ok(false),
                    Err(err) => Err(err),
                }
            }
            StoreInner::Local(root) => {
                let path = local_path(root, &clean)?;
                tokio::fs::try_exists(&path)
                    .await
                    .map_err(|_| ApiError::new(ErrorCode::Internal))
            }
        }
    }

    pub async fn get(&self, key: &str) -> Result<Vec<u8>, ApiError> {
        let clean = sanitize_key(key)?;
        match &self.inner {
            StoreInner::S3(backend) => {
                backend
                    .signed_request(
                        Method::GET,
                        &format!("/{}/{clean}", backend.cfg.bucket),
                        &[],
                        None,
                    )
                    .await
            }
            StoreInner::Local(root) => {
                let path = local_path(root, &clean)?;
                tokio::fs::read(&path)
                    .await
                    .map_err(|_| ApiError::new(ErrorCode::NotFound))
            }
        }
    }

    /// Succeeds only when the object is gone, including when it was gone already. Any other outcome
    /// is an error, so a caller never forgets a key that still names stored bytes.
    pub async fn delete(&self, key: &str) -> Result<(), ApiError> {
        let clean = sanitize_key(key)?;
        match &self.inner {
            StoreInner::S3(backend) => {
                let bucket = format!("/{}", backend.cfg.bucket);
                let path = format!("{bucket}/{clean}");
                match backend
                    .signed_request(Method::DELETE, &path, &[], None)
                    .await
                {
                    Ok(_) => Ok(()),
                    // 404 also means "no such bucket", which says nothing about the object.
                    Err(err) if err.code == ErrorCode::NotFound => backend
                        .signed_request(Method::HEAD, &bucket, &[], None)
                        .await
                        .map(|_| ())
                        .map_err(|_| ApiError::new(ErrorCode::Internal)),
                    Err(err) => Err(err),
                }
            }
            StoreInner::Local(root) => {
                let path = local_path(root, &clean)?;
                match tokio::fs::remove_file(&path).await {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(err) => {
                        warn!(error = %err.kind(), "local object delete failed");
                        Err(ApiError::new(ErrorCode::Internal))
                    }
                }
            }
        }
    }
}

impl S3Backend {
    async fn ensure_bucket(&self) -> Result<(), ApiError> {
        self.bucket_ready
            .get_or_try_init(|| async {
                let path = format!("/{}", self.cfg.bucket);
                match self.signed_request(Method::HEAD, &path, &[], None).await {
                    Ok(_) => Ok(()),
                    Err(_) => {
                        // Create the bucket on first use (idempotent if another node raced us).
                        match self.signed_request(Method::PUT, &path, &[], None).await {
                            Ok(_) => Ok(()),
                            Err(err) => {
                                warn!(bucket = %self.cfg.bucket, "S3 bucket create returned error; retrying HEAD");
                                self.signed_request(Method::HEAD, &path, &[], None)
                                    .await
                                    .map(|_| ())
                                    .map_err(|_| err)
                            }
                        }
                    }
                }
            })
            .await
            .copied()
    }

    async fn signed_request(
        &self,
        method: Method,
        canonical_uri: &str,
        body: &[u8],
        content_type: Option<&str>,
    ) -> Result<Vec<u8>, ApiError> {
        let full_url = format!("{}{canonical_uri}", self.cfg.endpoint);
        let parsed = Url::parse(&full_url).map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let host = host_header(&parsed)?;
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let payload_hash = sha256_hex(body);

        let canonical_headers =
            format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical_request = format!(
            "{}\n{}\n\n{}\n{}\n{}",
            method.as_str(),
            canonical_uri,
            canonical_headers,
            signed_headers,
            payload_hash
        );
        let scope = format!("{date_stamp}/{}/s3/aws4_request", self.cfg.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            sha256_hex(canonical_request.as_bytes())
        );
        let signature = sigv4_sign(
            &self.cfg.secret_key,
            &date_stamp,
            &self.cfg.region,
            "s3",
            &string_to_sign,
        )?;
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            self.cfg.access_key
        );

        let mut req = self
            .client
            .request(method.clone(), parsed)
            .header("host", &host)
            .header("x-amz-content-sha256", &payload_hash)
            .header("x-amz-date", &amz_date)
            .header("authorization", auth);
        if let Some(ct) = content_type {
            req = req.header("content-type", ct);
        }
        if !body.is_empty() || method == Method::PUT {
            req = req.body(body.to_vec());
        }
        let res = req.send().await.map_err(|err| {
            warn!(error = %err.without_url(), "S3 request failed");
            ApiError::new(ErrorCode::Internal)
        })?;
        let status = res.status();
        let bytes = res
            .bytes()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if status.is_success() {
            Ok(bytes.to_vec())
        } else if status.as_u16() == 404 {
            Err(ApiError::new(ErrorCode::NotFound))
        } else {
            warn!(status = %status, code = s3_error_code(&bytes), "S3 error response");
            Err(ApiError::new(ErrorCode::Internal))
        }
    }
}

/// The `<Code>` of an S3 error document. The rest of it repeats the object key.
fn s3_error_code(body: &[u8]) -> &str {
    std::str::from_utf8(body)
        .ok()
        .and_then(|text| text.split_once("<Code>")?.1.split_once("</Code>"))
        .map(|(code, _)| code)
        .filter(|code| code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or("unknown")
}

fn sanitize_key(key: &str) -> Result<String, ApiError> {
    let trimmed = key.trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    Ok(trimmed.to_owned())
}

fn local_path(root: &Path, clean_key: &str) -> Result<PathBuf, ApiError> {
    let mut out = root.to_path_buf();
    for seg in clean_key.split('/') {
        out.push(seg);
    }
    if !out.starts_with(root) {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    Ok(out)
}

fn host_header(url: &Url) -> Result<String, ApiError> {
    let host = url
        .host_str()
        .ok_or_else(|| ApiError::new(ErrorCode::Internal))?;
    Ok(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    })
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<Vec<u8>, ApiError> {
    let mut mac =
        HmacSha256::new_from_slice(key).map_err(|_| ApiError::new(ErrorCode::Internal))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn sigv4_sign(
    secret: &str,
    date: &str,
    region: &str,
    service: &str,
    string_to_sign: &str,
) -> Result<String, ApiError> {
    let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), date.as_bytes())?;
    let k_region = hmac_sha256(&k_date, region.as_bytes())?;
    let k_service = hmac_sha256(&k_region, service.as_bytes())?;
    let k_signing = hmac_sha256(&k_service, b"aws4_request")?;
    let sig = hmac_sha256(&k_signing, string_to_sign.as_bytes())?;
    Ok(hex_encode(&sig))
}

#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_encode(&digest)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use agents_kernel::ErrorCode;
    use axum::http::{Method, StatusCode};

    use super::{ObjectStore, S3Config, s3_error_code, sanitize_key, sigv4_sign};

    /// An S3 endpoint that answers every DELETE and every bucket HEAD with a fixed status.
    async fn s3_answering(delete: StatusCode, head: StatusCode) -> Result<ObjectStore, String> {
        let app = axum::Router::new().fallback(move |method: Method| async move {
            if method == Method::DELETE {
                delete
            } else {
                head
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|err| err.to_string())?;
        let endpoint = format!(
            "http://{}",
            listener.local_addr().map_err(|err| err.to_string())?
        );
        tokio::spawn(async move { axum::serve(listener, app).await });
        ObjectStore::s3(S3Config {
            endpoint,
            bucket: "b".to_owned(),
            region: "us-east-1".to_owned(),
            access_key: "k".to_owned(),
            secret_key: "s".to_owned(),
        })
    }

    #[tokio::test]
    async fn s3_delete_reports_everything_but_a_missing_object() -> Result<(), String> {
        for (delete, head, gone) in [
            (StatusCode::NO_CONTENT, StatusCode::OK, true),
            (StatusCode::NOT_FOUND, StatusCode::OK, true),
            (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND, false),
            (StatusCode::FORBIDDEN, StatusCode::OK, false),
            (StatusCode::SERVICE_UNAVAILABLE, StatusCode::OK, false),
        ] {
            let result = s3_answering(delete, head)
                .await?
                .delete("tenants/t/f")
                .await;
            assert_eq!(
                result.map_err(|err| err.code),
                if gone {
                    Ok(())
                } else {
                    Err(ErrorCode::Internal)
                },
                "DELETE {delete}, bucket HEAD {head}"
            );
        }
        Ok(())
    }

    #[test]
    fn s3_error_code_never_repeats_the_key() {
        let body = b"<Error><Code>AccessDenied</Code><Key>tenants/t/files/f/cv.pdf</Key></Error>";
        assert_eq!(s3_error_code(body), "AccessDenied");
        assert_eq!(s3_error_code(b"<Code>tenants/t/cv.pdf</Code>"), "unknown");
        assert_eq!(s3_error_code(b"cv.pdf"), "unknown");
    }

    #[test]
    fn sanitize_key_rejects_traversal_and_accepts_tenant_paths() {
        assert!(sanitize_key("../etc/passwd").is_err());
        assert!(sanitize_key("a/../b").is_err());
        assert!(sanitize_key("tenants/t1/files/f1/doc.pdf").is_ok());
    }

    #[test]
    fn sigv4_signature_is_deterministic_hex() {
        let sig = sigv4_sign(
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            "20130524",
            "us-east-1",
            "s3",
            "test",
        )
        .unwrap_or_default();
        assert_eq!(sig.len(), 64);
        assert!(sig.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[tokio::test]
    async fn local_object_store_round_trips_and_deletes() {
        let dir = std::env::temp_dir().join(format!("rantai-store-test-{}", uuid::Uuid::now_v7()));
        let store = ObjectStore::local(&dir);
        let key = "tenants/t1/files/f1/hello.txt";
        assert!(store.put(key, b"hello s3", "text/plain").await.is_ok());
        assert_eq!(store.get(key).await.ok(), Some(b"hello s3".to_vec()));
        assert!(store.delete(key).await.is_ok());
        assert!(store.get(key).await.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
