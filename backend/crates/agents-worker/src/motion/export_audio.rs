//! Live revalidation of a frozen audio-bed file grant for Motion export admission, load,
//! publication and delivery (re-audit N02).

use sqlx::PgConnection;
use uuid::Uuid;

use super::files::{MotionFileError, MotionFileUse, authorize_file_for_actor, normalize_sha256};

pub struct FrozenExportAudio<'a> {
    pub file_id: Uuid,
    pub source_kind: &'a str,
    pub authorized_user_id: Uuid,
    pub config: &'a str,
    pub object_key: &'a str,
    pub mime: &'a str,
    pub byte_size: i64,
    pub sha256: Option<&'a str>,
}

/// Reauthorizes the authorizing actor's live access to a frozen audio file and confirms that its
/// immutable identity still matches the export job.
///
/// # Errors
/// Returns [`MotionFileError::NotFound`] when live access or file identity no longer matches,
/// and [`MotionFileError::Internal`] for a database failure.
pub async fn verify_export_audio_grant(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    frozen: &FrozenExportAudio<'_>,
) -> Result<(), MotionFileError> {
    let file = authorize_file_for_actor(
        conn,
        tenant_id,
        frozen.authorized_user_id,
        frozen.file_id,
        MotionFileUse::Audio,
    )
    .await?;
    if file.source_kind != frozen.source_kind
        || file.object_key != frozen.object_key
        || !file.mime.eq_ignore_ascii_case(frozen.mime)
        || file.byte_size != frozen.byte_size
    {
        return Err(MotionFileError::NotFound);
    }
    let stored = file.stored_sha256.as_deref().and_then(normalize_sha256);
    let expected = frozen.sha256.and_then(normalize_sha256);
    if expected.is_some() && stored != expected {
        return Err(MotionFileError::NotFound);
    }
    let config = match stored.as_deref() {
        Some(sha) => format!("sha256:{sha}"),
        None => format!("object:{}:{}", file.object_key, file.byte_size),
    };
    if config != frozen.config {
        return Err(MotionFileError::NotFound);
    }
    Ok(())
}
