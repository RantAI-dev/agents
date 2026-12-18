//! Asset normalization jobs (spec §5–§6): pending → ready | failed.
//!
//! The job closes over one asset row under a lease. Source bytes are re-verified against the
//! recorded digest, normalized inside the bounded image boundary, then published as immutable
//! canonical and thumbnail renditions in private tenant-scoped storage. A revocation that lands
//! while the job runs discards the staged bytes instead of making them deliverable.

use agents_db::DbPool;
use agents_kernel::TenantId;
use agents_motion::image_normalize::{
    ImageFormat, ImageHeader, NormalizeError, NormalizedImage, inspect_image, normalize_image,
    normalize_png_rendition,
};
use agents_storage::ObjectStore;
use agents_storage::sha256_hex;
use serde_json::Value;
use tracing::instrument;
use uuid::Uuid;

use crate::WorkerError;
use crate::queue::{QueuedJob, complete_job, dequeue_next_fair};

/// Job kind enqueued when a chat message registers an image asset.
pub const ASSET_NORMALIZE_JOB_KIND: &str = "asset.normalize";

const LEASE_SECS: i64 = 300;
const ASSET_LEASE_SECONDS: i32 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AssetNormalizeReport {
    pub ready: u64,
    pub failed: u64,
    pub skipped: u64,
}

#[derive(Debug)]
struct SourceRow {
    object_key: String,
    sha256: String,
}

type ClaimedAsset = (String, Option<Uuid>, String);

fn payload_asset_id(payload: &Value) -> Option<Uuid> {
    payload
        .get("assetId")
        .and_then(Value::as_str)
        .and_then(|value| Uuid::parse_str(value).ok())
}

fn source_is_failed(code: &str) -> bool {
    matches!(
        code,
        "unsupported_media_type"
            | "malformed_media"
            | "animated_media"
            | "payload_too_large"
            | "decode_failed"
            | "encode_failed"
            | "source_missing"
            | "source_changed"
            | "incognito_source"
            | "sandbox_unavailable"
    )
}

fn direct_dev_ffmpeg_enabled() -> bool {
    agents_motion::image_normalize::dev_direct_ffmpeg_enabled()
        && std::env::var("RANTAI_ASSET_DIRECT_FFMPEG").ok().as_deref() == Some("1")
}

async fn normalize_asset_image(
    bytes: Vec<u8>,
    job_id: &str,
    attempt: i32,
) -> Result<NormalizedImage, NormalizeError> {
    let header = inspect_image(&bytes)?;
    match header.format {
        ImageFormat::Png => tokio::task::spawn_blocking(move || normalize_image(&bytes))
            .await
            .map_err(|_| NormalizeError::DecodeFailed)?,
        ImageFormat::Jpeg | ImageFormat::Webp => {
            let container =
                super::motion::normalize_media_in_boundary(&bytes, job_id, attempt).await;
            match container {
                Ok(png) => {
                    let orientation = header.orientation;
                    tokio::task::spawn_blocking(move || normalize_png_rendition(&png, orientation))
                        .await
                        .map_err(|_| NormalizeError::DecodeFailed)?
                }
                Err("sandbox_unavailable") if direct_dev_ffmpeg_enabled() => {
                    tokio::task::spawn_blocking(move || normalize_image(&bytes))
                        .await
                        .map_err(|_| NormalizeError::DecodeFailed)?
                }
                Err(code) => Err(match code {
                    "sandbox_unavailable" => NormalizeError::SandboxUnavailable,
                    "encode_failed" => NormalizeError::EncodeFailed,
                    _ => NormalizeError::DecodeFailed,
                }),
            }
        }
    }
}

/// Processes one claimed fixture-like job already dequeued by a caller.
///
/// # Errors
/// Returns a database or storage error when the job cannot be completed; input failures mark the
/// asset `failed` and still finish the job.
#[instrument(skip_all)]
pub(crate) async fn execute_asset_job(
    pool: &DbPool,
    store: &ObjectStore,
    job: &QueuedJob,
) -> Result<(), WorkerError> {
    let Some(asset_id) = payload_asset_id(&job.payload) else {
        let _ = complete_job(pool, job.id, job.attempts).await?;
        return Ok(());
    };
    let tenant = job.tenant_id;
    let tenant_uuid = tenant.as_uuid();

    // Claim the asset row and mark its processing lease so cleanup cannot delete it mid-flight.
    let claimed: Option<ClaimedAsset> = {
        let mut tx = pool.begin_tenant(tenant, Some(job.principal_id)).await?;
        let row = sqlx::query_as(
            "UPDATE assets \
             SET lease_until = now() + make_interval(secs => $3), updated_at = now() \
             WHERE tenant_id = $1 AND id = $2 AND revoked_at IS NULL \
               AND status IN ('pending', 'failed') \
             RETURNING source_kind, source_id, source_sha256",
        )
        .bind(tenant_uuid)
        .bind(asset_id)
        .bind(ASSET_LEASE_SECONDS)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    let Some((source_kind, source_id, expected_sha)) = claimed else {
        let _ = complete_job(pool, job.id, job.attempts).await?;
        return Ok(());
    };
    let Some(source_id) = source_id else {
        finish_failed(pool, tenant, asset_id, "source_missing").await?;
        let _ = complete_job(pool, job.id, job.attempts).await?;
        return Ok(());
    };

    let source = load_source(pool, tenant, source_kind.as_str(), source_id, &expected_sha).await?;
    let Some(source) = source else {
        finish_failed(pool, tenant, asset_id, "source_missing").await?;
        let _ = complete_job(pool, job.id, job.attempts).await?;
        return Ok(());
    };

    let bytes = match store.get(&source.object_key).await {
        Ok(bytes) => bytes,
        Err(_) => {
            finish_failed(pool, tenant, asset_id, "source_missing").await?;
            let _ = complete_job(pool, job.id, job.attempts).await?;
            return Ok(());
        }
    };
    if sha256_hex(&bytes) != expected_sha || sha256_hex(&bytes) != source.sha256 {
        finish_failed(pool, tenant, asset_id, "source_changed").await?;
        let _ = complete_job(pool, job.id, job.attempts).await?;
        return Ok(());
    }

    let normalized = match normalize_asset_image(bytes, &job.id.to_string(), job.attempts).await {
        Ok(normalized) => normalized,
        Err(error) => {
            finish_failed(pool, tenant, asset_id, error.code()).await?;
            let _ = complete_job(pool, job.id, job.attempts).await?;
            return Ok(());
        }
    };

    let canonical_key = format!("tenants/{tenant_uuid}/assets/{asset_id}/canonical.png");
    let thumbnail_key = format!("tenants/{tenant_uuid}/assets/{asset_id}/thumbnail.png");
    if store
        .put(&canonical_key, &normalized.canonical_png, "image/png")
        .await
        .is_err()
        || store
            .put(&thumbnail_key, &normalized.thumbnail_png, "image/png")
            .await
            .is_err()
    {
        finish_failed(pool, tenant, asset_id, "internal").await?;
        let _ = complete_job(pool, job.id, job.attempts).await?;
        return Ok(());
    }

    let mut tx = pool.begin_tenant(tenant, Some(job.principal_id)).await?;
    let current: Option<(String, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
        "SELECT status, revoked_at FROM assets \
         WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(tenant_uuid)
    .bind(asset_id)
    .fetch_optional(tx.conn())
    .await?;
    let Some((status, revoked_at)) = current else {
        tx.commit().await?;
        let _ = store.delete(&canonical_key).await;
        let _ = store.delete(&thumbnail_key).await;
        let _ = complete_job(pool, job.id, job.attempts).await?;
        return Ok(());
    };
    if revoked_at.is_some() || status == "revoked" {
        tx.commit().await?;
        let _ = store.delete(&canonical_key).await;
        let _ = store.delete(&thumbnail_key).await;
        let _ = complete_job(pool, job.id, job.attempts).await?;
        return Ok(());
    }

    let canonical_sha = sha256_hex(&normalized.canonical_png);
    let thumbnail_sha = sha256_hex(&normalized.thumbnail_png);
    let canonical_bytes = i64::try_from(normalized.canonical_png.len()).unwrap_or(0);
    let thumbnail_bytes = i64::try_from(normalized.thumbnail_png.len()).unwrap_or(0);
    let width = i32::try_from(normalized.width).unwrap_or(i32::MAX);
    let height = i32::try_from(normalized.height).unwrap_or(i32::MAX);
    let (thumb_width, thumb_height) = thumbnail_dimensions(normalized.width, normalized.height);
    sqlx::query(
        "INSERT INTO asset_renditions \
           (id, tenant_id, asset_id, variant, normalization_revision, mime, width, height, \
            byte_size, sha256, object_key) \
         VALUES ($1, $2, $3, 'canonical', 1, 'image/png', $4, $5, $6, $7, $8), \
                ($9, $2, $3, 'thumbnail', 1, 'image/png', $10, $11, $12, $13, $14) \
         ON CONFLICT (tenant_id, asset_id, variant, normalization_revision) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_uuid)
    .bind(asset_id)
    .bind(width)
    .bind(height)
    .bind(canonical_bytes)
    .bind(&canonical_sha)
    .bind(&canonical_key)
    .bind(Uuid::now_v7())
    .bind(thumb_width)
    .bind(thumb_height)
    .bind(thumbnail_bytes)
    .bind(&thumbnail_sha)
    .bind(&thumbnail_key)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "UPDATE assets SET status = 'ready', failure_code = NULL, lease_until = NULL, \
                           updated_at = now() \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_uuid)
    .bind(asset_id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let _ = complete_job(pool, job.id, job.attempts).await?;
    Ok(())
}

fn thumbnail_dimensions(width: u32, height: u32) -> (i32, i32) {
    let longest = width.max(height);
    if longest <= agents_motion::image_normalize::THUMBNAIL_MAX_SIDE {
        return (
            i32::try_from(width).unwrap_or(i32::MAX),
            i32::try_from(height).unwrap_or(i32::MAX),
        );
    }
    let scale = f64::from(agents_motion::image_normalize::THUMBNAIL_MAX_SIDE) / f64::from(longest);
    let scaled_w =
        i32::try_from((f64::from(width) * scale).round().max(1.0) as u32).unwrap_or(i32::MAX);
    let scaled_h =
        i32::try_from((f64::from(height) * scale).round().max(1.0) as u32).unwrap_or(i32::MAX);
    (scaled_w, scaled_h)
}

async fn load_source(
    pool: &DbPool,
    tenant: TenantId,
    source_kind: &str,
    source_id: Uuid,
    expected_sha: &str,
) -> Result<Option<SourceRow>, WorkerError> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let row: Option<(String, String, bool)> = match source_kind {
        "chat_attachment" => {
            sqlx::query_as(
                "SELECT object_key, sha256, is_incognito \
                 FROM chat_attachments \
                 WHERE tenant_id = $1 AND id = $2 \
                   AND (expires_at IS NULL OR expires_at > now())",
            )
            .bind(tenant.as_uuid())
            .bind(source_id)
            .fetch_optional(tx.conn())
            .await?
        }
        "project_file" => {
            sqlx::query_as(
                "SELECT object_key, '', false \
                 FROM project_files \
                 WHERE tenant_id = $1 AND id = $2",
            )
            .bind(tenant.as_uuid())
            .bind(source_id)
            .fetch_optional(tx.conn())
            .await?
        }
        _ => None,
    };
    tx.commit().await?;
    let Some((object_key, sha256, is_incognito)) = row else {
        return Ok(None);
    };
    if is_incognito {
        return Ok(None);
    }
    Ok(Some(SourceRow {
        object_key,
        sha256: if sha256.is_empty() {
            expected_sha.to_owned()
        } else {
            sha256
        },
    }))
}

async fn finish_failed(
    pool: &DbPool,
    tenant: TenantId,
    asset_id: Uuid,
    code: &str,
) -> Result<(), WorkerError> {
    let failure = if source_is_failed(code) {
        code
    } else {
        "internal"
    };
    let mut tx = pool.begin_tenant(tenant, None).await?;
    sqlx::query(
        "UPDATE assets SET status = 'failed', failure_code = $3, lease_until = NULL, \
                           updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND revoked_at IS NULL",
    )
    .bind(tenant.as_uuid())
    .bind(asset_id)
    .bind(failure)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Claims and runs one due asset normalization job for `tenant_id` (or any tenant when `None`).
///
/// Returns `false` when nothing was due.
///
/// # Errors
/// Returns a database error when the queue or asset row cannot be read.
#[instrument(skip_all)]
pub async fn run_next_asset_normalization_job(
    pool: &DbPool,
    store: &ObjectStore,
    tenant_id: Option<TenantId>,
) -> Result<bool, WorkerError> {
    let Some(job) =
        dequeue_next_fair(pool, LEASE_SECS, &[ASSET_NORMALIZE_JOB_KIND], tenant_id).await?
    else {
        return Ok(false);
    };
    execute_asset_job(pool, store, &job).await?;
    Ok(true)
}

/// Drains every due normalization job for one tenant, bounded by `limit`.
///
/// # Errors
/// Returns a database or storage error when a job cannot finish.
#[instrument(skip_all)]
pub async fn run_asset_normalization_jobs(
    pool: &DbPool,
    store: &ObjectStore,
    tenant_id: Option<TenantId>,
    limit: usize,
) -> Result<AssetNormalizeReport, WorkerError> {
    let mut report = AssetNormalizeReport::default();
    for _ in 0..limit.max(1) {
        if !run_next_asset_normalization_job(pool, store, tenant_id).await? {
            break;
        }
        report.ready += 1;
    }
    Ok(report)
}

/// The image header of a source object, used by tests and callers that only need dimensions.
///
/// # Errors
/// Returns a typed normalization error when the bytes are not supported.
pub fn inspect_source(
    bytes: &[u8],
) -> Result<ImageHeader, agents_motion::image_normalize::NormalizeError> {
    agents_motion::image_normalize::inspect_image(bytes)
}
