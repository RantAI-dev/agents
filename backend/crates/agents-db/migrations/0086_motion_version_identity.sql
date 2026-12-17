-- Motion saved-build identity (re-audit N09): persist the immutable design revision alongside the
-- saved engine, fonts and source; keep a ready proof when an artifact becomes unavailable; and
-- bound failed/unavailable artifact retries and backoff in due discovery.

ALTER TABLE prism_motion_artifacts
  ADD COLUMN IF NOT EXISTS design_revision TEXT NOT NULL DEFAULT '';

ALTER TABLE prism_motion_artifacts
  DROP CONSTRAINT IF EXISTS ck_prism_motion_artifacts_ready;
ALTER TABLE prism_motion_artifacts
  ADD CONSTRAINT ck_prism_motion_artifacts_ready
  CHECK (state <> 'ready' OR poster_sha256 IS NOT NULL);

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
