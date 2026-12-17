-- Motion worker sweeps find only tenants with due work before opening tenant transactions.
-- The maintenance role may SELECT the due rows across tenants; every claim and write remains
-- scoped to the tenant transaction by the existing policies. Partial indexes cover each due scan.

-- ---------------------------------------------------------------------------
-- Cross-tenant read policies for due-tenant discovery
-- ---------------------------------------------------------------------------

DROP POLICY IF EXISTS prisms_maintenance_motion_sweep ON prisms;
CREATE POLICY prisms_maintenance_motion_sweep ON prisms
  FOR SELECT TO rantai_maintenance
  USING (kind = 'motion' AND deleted_at IS NULL);

DROP POLICY IF EXISTS prism_versions_maintenance_motion_sweep ON prism_versions;
CREATE POLICY prism_versions_maintenance_motion_sweep ON prism_versions
  FOR SELECT TO rantai_maintenance
  USING (
    EXISTS (
      SELECT 1 FROM prisms p
      WHERE p.tenant_id = prism_versions.tenant_id
        AND p.id = prism_versions.prism_id
        AND p.kind = 'motion'
        AND p.deleted_at IS NULL
    )
  );

DROP POLICY IF EXISTS prism_comments_maintenance_motion_sweep ON prism_comments;
CREATE POLICY prism_comments_maintenance_motion_sweep ON prism_comments
  FOR SELECT TO rantai_maintenance
  USING (parent_id IS NULL AND anchor_kind = 'motion' AND status = 'open');

DROP POLICY IF EXISTS prism_comment_placements_maintenance_motion_sweep
  ON prism_comment_placements;
CREATE POLICY prism_comment_placements_maintenance_motion_sweep ON prism_comment_placements
  FOR SELECT TO rantai_maintenance
  USING (
    EXISTS (
      SELECT 1 FROM prism_comments c
      WHERE c.tenant_id = prism_comment_placements.tenant_id
        AND c.prism_id = prism_comment_placements.prism_id
        AND c.id = prism_comment_placements.root_id
        AND c.parent_id IS NULL
        AND c.anchor_kind = 'motion'
        AND c.status = 'open'
    )
  );

DROP POLICY IF EXISTS prism_motion_artifacts_maintenance_motion_sweep
  ON prism_motion_artifacts;
CREATE POLICY prism_motion_artifacts_maintenance_motion_sweep ON prism_motion_artifacts
  FOR SELECT TO rantai_maintenance
  USING (true);

DROP POLICY IF EXISTS prism_motion_proposals_maintenance_motion_sweep
  ON prism_motion_proposals;
CREATE POLICY prism_motion_proposals_maintenance_motion_sweep ON prism_motion_proposals
  FOR SELECT TO rantai_maintenance
  USING (
    (state IN ('queued', 'generating', 'validating') AND expires_at > now())
    OR (
      candidate_body IS NOT NULL
      AND candidate_digest IS NOT NULL
      AND state IN ('ready', 'accepted')
    )
  );

DROP POLICY IF EXISTS prism_motion_proposal_artifacts_maintenance_motion_sweep
  ON prism_motion_proposal_artifacts;
CREATE POLICY prism_motion_proposal_artifacts_maintenance_motion_sweep
  ON prism_motion_proposal_artifacts
  FOR SELECT TO rantai_maintenance
  USING (true);

DROP POLICY IF EXISTS prism_motion_storyboards_maintenance_motion_sweep
  ON prism_motion_storyboards;
CREATE POLICY prism_motion_storyboards_maintenance_motion_sweep ON prism_motion_storyboards
  FOR SELECT TO rantai_maintenance
  USING (state = 'building');

DROP POLICY IF EXISTS prism_motion_exports_maintenance_motion_sweep ON prism_motion_exports;
CREATE POLICY prism_motion_exports_maintenance_motion_sweep ON prism_motion_exports
  FOR SELECT TO rantai_maintenance
  USING (
    status IN ('queued', 'running')
    OR (output_object_key IS NOT NULL AND output_expired_at IS NULL)
  );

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
