-- Motion worker sweeps find only tenants with due work before opening tenant transactions.
--
-- Due-tenant discovery returns tenant ids only. Each sweep calls a SECURITY DEFINER function owned
-- by the migration role; the maintenance role gets EXECUTE on those functions but no cross-tenant
-- table read on content. The migrator-only SELECT policies below are needed because these tables
-- use FORCE RLS and the definer functions query them across tenants. Every claim and write still
-- runs tenant-scoped under the existing policies, and partial indexes cover each due scan.

-- ---------------------------------------------------------------------------
-- Narrow migrator SELECT policies for the definer functions
-- ---------------------------------------------------------------------------

DROP POLICY IF EXISTS prisms_definer_motion_sweep ON prisms;
CREATE POLICY prisms_definer_motion_sweep ON prisms
  FOR SELECT TO rantai_migrator
  USING (kind = 'motion' AND deleted_at IS NULL);

DROP POLICY IF EXISTS prism_versions_definer_motion_sweep ON prism_versions;
CREATE POLICY prism_versions_definer_motion_sweep ON prism_versions
  FOR SELECT TO rantai_migrator
  USING (
    EXISTS (
      SELECT 1 FROM public.prisms p
      WHERE p.tenant_id = prism_versions.tenant_id
        AND p.id = prism_versions.prism_id
        AND p.kind = 'motion'
        AND p.deleted_at IS NULL
    )
  );

DROP POLICY IF EXISTS prism_comments_definer_motion_sweep ON prism_comments;
CREATE POLICY prism_comments_definer_motion_sweep ON prism_comments
  FOR SELECT TO rantai_migrator
  USING (parent_id IS NULL AND anchor_kind = 'motion' AND status = 'open');

DROP POLICY IF EXISTS prism_comment_placements_definer_motion_sweep
  ON prism_comment_placements;
CREATE POLICY prism_comment_placements_definer_motion_sweep ON prism_comment_placements
  FOR SELECT TO rantai_migrator
  USING (
    EXISTS (
      SELECT 1 FROM public.prism_comments c
      WHERE c.tenant_id = prism_comment_placements.tenant_id
        AND c.prism_id = prism_comment_placements.prism_id
        AND c.id = prism_comment_placements.root_id
        AND c.parent_id IS NULL
        AND c.anchor_kind = 'motion'
        AND c.status = 'open'
    )
  );

DROP POLICY IF EXISTS prism_motion_artifacts_definer_motion_sweep
  ON prism_motion_artifacts;
CREATE POLICY prism_motion_artifacts_definer_motion_sweep ON prism_motion_artifacts
  FOR SELECT TO rantai_migrator
  USING (
    EXISTS (
      SELECT 1 FROM public.prism_versions v
      JOIN public.prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id
      WHERE v.tenant_id = prism_motion_artifacts.tenant_id
        AND v.prism_id = prism_motion_artifacts.prism_id
        AND v.version = prism_motion_artifacts.version
        AND p.kind = 'motion'
        AND p.deleted_at IS NULL
    )
  );

DROP POLICY IF EXISTS prism_motion_proposals_definer_motion_sweep
  ON prism_motion_proposals;
CREATE POLICY prism_motion_proposals_definer_motion_sweep ON prism_motion_proposals
  FOR SELECT TO rantai_migrator
  USING (
    (state IN ('queued', 'generating', 'validating') AND expires_at > now())
    OR (
      candidate_body IS NOT NULL
      AND candidate_digest IS NOT NULL
      AND state IN ('ready', 'accepted')
    )
  );

DROP POLICY IF EXISTS prism_motion_proposal_artifacts_definer_motion_sweep
  ON prism_motion_proposal_artifacts;
CREATE POLICY prism_motion_proposal_artifacts_definer_motion_sweep
  ON prism_motion_proposal_artifacts
  FOR SELECT TO rantai_migrator
  USING (
    EXISTS (
      SELECT 1 FROM public.prism_motion_proposals p
      WHERE p.tenant_id = prism_motion_proposal_artifacts.tenant_id
        AND p.prism_id = prism_motion_proposal_artifacts.prism_id
        AND p.id = prism_motion_proposal_artifacts.proposal_id
        AND p.candidate_body IS NOT NULL
        AND p.candidate_digest IS NOT NULL
        AND p.state IN ('ready', 'accepted')
    )
  );

DROP POLICY IF EXISTS prism_motion_storyboards_definer_motion_sweep
  ON prism_motion_storyboards;
CREATE POLICY prism_motion_storyboards_definer_motion_sweep ON prism_motion_storyboards
  FOR SELECT TO rantai_migrator
  USING (state = 'building');

DROP POLICY IF EXISTS prism_motion_exports_definer_motion_sweep ON prism_motion_exports;
CREATE POLICY prism_motion_exports_definer_motion_sweep ON prism_motion_exports
  FOR SELECT TO rantai_migrator
  USING (
    status IN ('queued', 'running')
    OR (output_object_key IS NOT NULL AND output_expired_at IS NULL)
  );

-- ---------------------------------------------------------------------------
-- Due-tenant discovery functions (tenant ids only)
-- ---------------------------------------------------------------------------
-- Conditions mirror the per-tenant claims and the Rust constants:
-- artifact lease 600s, attempt cap 3, backoff 60s, engine fingerprint motion-engine/1;
-- proposal/storyboard lease 180s; export attempt cap 3.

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
        OR (a.state = 'failed' AND a.attempts < 3
            AND a.updated_at < now() - make_interval(secs => 60))
        OR (a.state IN ('ready', 'unavailable')
            AND (a.source_sha256 <> v.content_sha256
                 OR a.engine_fingerprint <> 'motion-engine/1'))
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
      AND p.candidate_digest IS NOT NULL AND p.state IN ('ready', 'accepted')
      AND (
        a.proposal_id IS NULL
        OR a.state = 'pending'
        OR (a.state = 'rendering'
            AND (a.claimed_at IS NULL
                 OR a.claimed_at < now() - make_interval(secs => 600)))
        OR (a.state = 'failed' AND a.attempts < 3
            AND a.updated_at < now() - make_interval(secs => 60))
        OR (a.state IN ('ready', 'unavailable')
            AND (a.source_sha256 <> p.candidate_digest
                 OR a.engine_fingerprint <> 'motion-engine/1'))
      )
  ) due
  ORDER BY tenant_id
$$;

REVOKE ALL ON FUNCTION motion_due_artifact_tenants() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION motion_due_artifact_tenants() TO rantai_maintenance;

CREATE OR REPLACE FUNCTION motion_due_proposal_tenants()
RETURNS SETOF uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  SELECT DISTINCT tenant_id
  FROM public.prism_motion_proposals
  WHERE expires_at > now()
    AND (
      (state = 'queued'
       AND updated_at < now() - make_interval(secs => 180))
      OR (state IN ('generating', 'validating')
          AND (claimed_at IS NULL
               OR claimed_at < now() - make_interval(secs => 180)))
    )
  ORDER BY tenant_id
$$;

REVOKE ALL ON FUNCTION motion_due_proposal_tenants() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION motion_due_proposal_tenants() TO rantai_maintenance;

CREATE OR REPLACE FUNCTION motion_due_storyboard_tenants()
RETURNS SETOF uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  SELECT DISTINCT tenant_id
  FROM public.prism_motion_storyboards
  WHERE state = 'building'
    AND (claimed_at IS NULL
         OR claimed_at < now() - make_interval(secs => 180))
  ORDER BY tenant_id
$$;

REVOKE ALL ON FUNCTION motion_due_storyboard_tenants() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION motion_due_storyboard_tenants() TO rantai_maintenance;

CREATE OR REPLACE FUNCTION motion_due_export_tenants()
RETURNS SETOF uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  SELECT DISTINCT tenant_id
  FROM public.prism_motion_exports
  WHERE (status = 'queued' AND (cancel_requested OR run_after <= now()))
     OR (status = 'running'
         AND (lease_expires_at IS NULL OR lease_expires_at <= now())
         AND (attempts >= 3 OR cancel_requested = false))
  ORDER BY tenant_id
$$;

REVOKE ALL ON FUNCTION motion_due_export_tenants() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION motion_due_export_tenants() TO rantai_maintenance;

CREATE OR REPLACE FUNCTION motion_due_export_cleanup_tenants()
RETURNS SETOF uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  SELECT DISTINCT e.tenant_id
  FROM public.prism_motion_exports e
  WHERE e.output_object_key IS NOT NULL
    AND e.output_expired_at IS NULL
    AND (
      (e.status = 'succeeded' AND e.expires_at IS NOT NULL AND e.expires_at <= now())
      OR e.status IN ('failed', 'cancelled')
      OR NOT EXISTS (
        SELECT 1 FROM public.prisms p
        WHERE p.tenant_id = e.tenant_id AND p.id = e.prism_id
          AND p.deleted_at IS NULL
      )
    )
  ORDER BY e.tenant_id
$$;

REVOKE ALL ON FUNCTION motion_due_export_cleanup_tenants() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION motion_due_export_cleanup_tenants() TO rantai_maintenance;

-- ---------------------------------------------------------------------------
-- Partial indexes for each due condition
-- ---------------------------------------------------------------------------

CREATE INDEX IF NOT EXISTS idx_prisms_motion_sweep
  ON prisms (tenant_id, id)
  WHERE kind = 'motion' AND deleted_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_prism_comments_motion_open
  ON prism_comments (tenant_id, prism_id, version)
  WHERE parent_id IS NULL AND anchor_kind = 'motion' AND status = 'open';

CREATE INDEX IF NOT EXISTS idx_prism_motion_artifacts_pending
  ON prism_motion_artifacts (tenant_id)
  WHERE state = 'pending';

CREATE INDEX IF NOT EXISTS idx_prism_motion_artifacts_rendering
  ON prism_motion_artifacts (tenant_id, claimed_at)
  WHERE state = 'rendering';

CREATE INDEX IF NOT EXISTS idx_prism_motion_artifacts_failed
  ON prism_motion_artifacts (tenant_id, updated_at)
  WHERE state = 'failed';

CREATE INDEX IF NOT EXISTS idx_prism_motion_proposals_due_queued
  ON prism_motion_proposals (tenant_id, updated_at)
  WHERE state = 'queued';

CREATE INDEX IF NOT EXISTS idx_prism_motion_proposals_due_claimed
  ON prism_motion_proposals (tenant_id, claimed_at)
  WHERE state IN ('generating', 'validating');

CREATE INDEX IF NOT EXISTS idx_prism_motion_proposals_candidate_artifacts
  ON prism_motion_proposals (tenant_id, updated_at, id)
  WHERE candidate_body IS NOT NULL
    AND candidate_digest IS NOT NULL
    AND state IN ('ready', 'accepted');

CREATE INDEX IF NOT EXISTS idx_prism_motion_proposal_artifacts_pending
  ON prism_motion_proposal_artifacts (tenant_id)
  WHERE state = 'pending';

CREATE INDEX IF NOT EXISTS idx_prism_motion_proposal_artifacts_rendering
  ON prism_motion_proposal_artifacts (tenant_id, claimed_at)
  WHERE state = 'rendering';

CREATE INDEX IF NOT EXISTS idx_prism_motion_proposal_artifacts_failed
  ON prism_motion_proposal_artifacts (tenant_id, updated_at)
  WHERE state = 'failed';

CREATE INDEX IF NOT EXISTS idx_prism_motion_storyboards_due
  ON prism_motion_storyboards (tenant_id, claimed_at)
  WHERE state = 'building';

CREATE INDEX IF NOT EXISTS idx_prism_motion_exports_due_queued
  ON prism_motion_exports (tenant_id, run_after)
  WHERE status = 'queued';
