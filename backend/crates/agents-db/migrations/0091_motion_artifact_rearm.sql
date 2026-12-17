-- Bounded re-arm of exhausted Motion version artifacts (re-audit N09).
--
-- Ordinary retries stay capped at three attempts with a 60s backoff. An exhausted row whose
-- transient unavailable error was caused by a missing retained pair or asset may be re-armed once
-- per changed availability key, tracked by recovery_key/recovery_generation, while preserving the
-- last proof. `identity_unavailable` is terminal and never retried.

ALTER TABLE prism_motion_artifacts
  ADD COLUMN IF NOT EXISTS recovery_key TEXT NOT NULL DEFAULT '',
  ADD COLUMN IF NOT EXISTS recovery_generation INTEGER NOT NULL DEFAULT 0;

ALTER TABLE prism_motion_artifacts
  DROP CONSTRAINT IF EXISTS ck_prism_motion_artifacts_recovery_generation;
ALTER TABLE prism_motion_artifacts
  ADD CONSTRAINT ck_prism_motion_artifacts_recovery_generation
  CHECK (recovery_generation >= 0);

CREATE OR REPLACE FUNCTION motion_due_artifact_tenants()
RETURNS SETOF uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  SELECT DISTINCT tenant_id FROM (
    SELECT v.tenant_id
    FROM public.prism_versions v
    JOIN public.prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id
    LEFT JOIN public.prism_motion_artifacts a
      ON a.tenant_id = v.tenant_id AND a.prism_id = v.prism_id AND a.version = v.version
    WHERE p.kind = 'motion' AND p.deleted_at IS NULL
      AND (
        a.version IS NULL
        OR a.state = 'pending'
        OR (a.state = 'rendering'
            AND (a.claimed_at IS NULL
                 OR a.claimed_at < now() - make_interval(secs => 600)))
        OR (a.state IN ('failed', 'unavailable') AND a.attempts < 3
            AND a.updated_at < now() - make_interval(secs => 60)
            AND COALESCE(a.error_code, '') <> 'identity_unavailable')
        OR (a.state = 'unavailable' AND a.attempts >= 3
            AND a.error_code IN ('sandbox_unavailable', 'asset_unavailable', 'timeout'))
        OR (a.state = 'ready'
            AND a.source_sha256 <> v.content_sha256)
      )
    UNION
    SELECT v.tenant_id
    FROM public.prism_versions v
    JOIN public.prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id
    WHERE p.kind = 'motion' AND p.deleted_at IS NULL
      AND EXISTS (
        SELECT 1 FROM public.prism_comments c
        WHERE c.tenant_id = v.tenant_id AND c.prism_id = v.prism_id
          AND c.parent_id IS NULL AND c.anchor_kind = 'motion' AND c.status = 'open'
          AND c.version < v.version
          AND NOT EXISTS (
            SELECT 1 FROM public.prism_comment_placements pl
            WHERE pl.tenant_id = c.tenant_id AND pl.prism_id = c.prism_id
              AND pl.root_id = c.id AND pl.version = v.version
          )
      )
    UNION
    SELECT p.tenant_id
    FROM public.prism_motion_proposals p
    LEFT JOIN public.prism_motion_proposal_artifacts a
      ON a.tenant_id = p.tenant_id AND a.prism_id = p.prism_id AND a.proposal_id = p.id
    WHERE p.candidate_body IS NOT NULL
      AND p.candidate_digest IS NOT NULL
      AND p.state IN ('validating', 'ready', 'accepted')
      AND (p.state <> 'validating' OR p.expires_at > now())
      AND (
        a.proposal_id IS NULL
        OR a.state = 'pending'
        OR (a.state = 'rendering'
            AND (a.claimed_at IS NULL
                 OR a.claimed_at < now() - make_interval(secs => 600)))
        OR (a.state = 'failed' AND a.attempts < 3
            AND a.updated_at < now() - make_interval(secs => 60))
        OR a.state = 'unavailable'
        OR (a.state = 'ready'
            AND a.source_sha256 <> p.candidate_digest)
      )
  ) due
  ORDER BY tenant_id
$$;

REVOKE ALL ON FUNCTION motion_due_artifact_tenants() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION motion_due_artifact_tenants() TO rantai_maintenance;
