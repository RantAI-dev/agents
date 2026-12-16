-- Motion proposal generation claims and recovery (§6, §8).
-- A running generator owns a row through (attempts, claimed_at); stale claims are reclaimed by the
-- worker sweep up to an attempt cap, and every final write is fenced on the same claim.

ALTER TABLE prism_motion_proposals
  ADD COLUMN IF NOT EXISTS claimed_at TIMESTAMPTZ,
  ADD COLUMN IF NOT EXISTS attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0);

CREATE INDEX IF NOT EXISTS idx_prism_motion_proposals_recovery
  ON prism_motion_proposals (tenant_id, updated_at)
  WHERE state IN ('queued', 'generating', 'validating');

-- The worker runs proposal generation under rantai_maintenance and must read the tenant's L1
-- pseudonymization policy before calling the model. RLS is already forced on the table and its
-- tenant policy applies to every role; only the missing read grant is added.
GRANT SELECT ON TABLE tenant_ai_policies TO rantai_maintenance;
