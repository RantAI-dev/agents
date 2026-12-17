//! Visual-proof verification and promotion for Motion proposal candidates.

use uuid::Uuid;

use super::artifacts::normalize_declared_hash;

type LockedProposal = (
    String,
    i32,
    Option<String>,
    Option<String>,
    bool,
    Option<i32>,
);

/// Checks that a proposal's candidate has a verified visual proof for this digest and engine:
/// the artifact row is ready for the digest and engine and every candidate asset has its still.
pub async fn proposal_visual_proof_in_conn(
    conn: &mut sqlx::PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    proposal_id: Uuid,
    candidate_digest: &str,
    candidate_body: &str,
) -> Result<bool, &'static str> {
    let scene = match agents_prism::validate_scene(
        candidate_body.as_bytes(),
        agents_prism::ValidateOptions { max_schema: 2 },
    ) {
        Ok(scene) => scene,
        Err(_) => return Ok(false),
    };
    let ready: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM prism_motion_proposal_artifacts \
         WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3 \
           AND state = 'ready' AND lower(source_sha256) = lower($4) \
           AND engine_fingerprint = $5)",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(proposal_id)
    .bind(candidate_digest)
    .bind(agents_motion::ENGINE_FINGERPRINT)
    .fetch_one(&mut *conn)
    .await
    .map_err(|_| "internal")?;
    if !ready {
        return Ok(false);
    }
    let stills: Vec<(String, String)> = sqlx::query_as(
        "SELECT asset_id, source_sha256 FROM prism_motion_proposal_stills \
         WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(proposal_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(|_| "internal")?;
    for asset in &scene.assets {
        let Some((_, source)) = stills.iter().find(|(id, _)| id == &asset.id) else {
            return Ok(false);
        };
        let expected = normalize_declared_hash(&asset.hash).ok_or("internal")?;
        let stored = normalize_declared_hash(source).ok_or("internal")?;
        if expected != stored {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Promotes a valid `validating` proposal to `ready` under row locks once its matching visual
/// proof exists and the published head is still its base version.
pub async fn promote_verified_proposal(
    conn: &mut sqlx::PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    proposal_id: Uuid,
) -> Result<bool, &'static str> {
    let prism: Option<(String, i32)> = sqlx::query_as(
        "SELECT kind, latest_version FROM prisms \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| "internal")?;
    let Some((kind, latest_version)) = prism else {
        return Ok(false);
    };
    if kind != "motion" {
        return Ok(false);
    }
    let proposal: Option<LockedProposal> = sqlx::query_as(
        "SELECT state, base_version, candidate_digest, candidate_body, expires_at > now(), \
                    accepted_version \
             FROM prism_motion_proposals \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(proposal_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| "internal")?;
    let Some((state, base_version, candidate_digest, candidate_body, unexpired, accepted_version)) =
        proposal
    else {
        return Ok(false);
    };
    if state != "validating"
        || base_version != latest_version
        || !unexpired
        || accepted_version.is_some()
    {
        return Ok(false);
    }
    let (Some(digest), Some(body)) = (candidate_digest, candidate_body) else {
        return Ok(false);
    };
    if !proposal_visual_proof_in_conn(conn, tenant_id, prism_id, proposal_id, &digest, &body)
        .await?
    {
        return Ok(false);
    }
    let updated = sqlx::query(
        "UPDATE prism_motion_proposals \
         SET state = 'ready', updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND state = 'validating' \
           AND candidate_digest = $4 AND candidate_body = $5 \
           AND expires_at > now() AND accepted_version IS NULL",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(proposal_id)
    .bind(&digest)
    .bind(&body)
    .execute(&mut *conn)
    .await
    .map_err(|_| "internal")?
    .rows_affected()
        == 1;
    Ok(updated)
}
