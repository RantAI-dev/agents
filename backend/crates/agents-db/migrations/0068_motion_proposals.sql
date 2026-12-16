-- Motion edit proposals: durable proposal rows and their selected thread roots (§6).
-- Every version reference uses a composite tenant/Prism/version key; all new tables use FORCE RLS.

ALTER TABLE usage_events DROP CONSTRAINT IF EXISTS usage_events_purpose_check;
ALTER TABLE usage_events ADD CONSTRAINT usage_events_purpose_check
  CHECK (purpose IN ('chat', 'decision', 'guard', 'memory', 'draft', 'eval', 'agent_test', 'prism_repair', 'prism_motion_proposal'));

CREATE TABLE IF NOT EXISTS prism_motion_proposals (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  base_version INTEGER NOT NULL CHECK (base_version > 0),
  owner_user_id UUID NOT NULL REFERENCES users(id),
  state TEXT NOT NULL DEFAULT 'queued'
    CHECK (state IN ('queued', 'generating', 'validating', 'ready', 'accepted',
                     'failed', 'needs_input', 'stale', 'discarded', 'expired')),
  scope TEXT NOT NULL DEFAULT 'target_in_scene',
  allow_duration_change BOOLEAN NOT NULL DEFAULT false,
  allow_asset_replacement BOOLEAN NOT NULL DEFAULT false,
  allow_reparenting BOOLEAN NOT NULL DEFAULT false,
  instruction TEXT,
  selected_threads_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  context_json JSONB NOT NULL DEFAULT '{}'::jsonb,
  affected_scope_json JSONB NOT NULL DEFAULT '{}'::jsonb,
  operations_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  outcomes_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  candidate_digest TEXT,
  candidate_body TEXT,
  duration_delta_frames INTEGER NOT NULL DEFAULT 0,
  model TEXT,
  error_code TEXT,
  diagnostics_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  accepted_version INTEGER CHECK (accepted_version IS NULL OR accepted_version > 0),
  expires_at TIMESTAMPTZ NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, prism_id, id),
  CONSTRAINT fk_prism_motion_proposals_prism
    FOREIGN KEY (tenant_id, prism_id)
    REFERENCES prisms (tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_prism_motion_proposals_base_version
    FOREIGN KEY (tenant_id, prism_id, base_version)
    REFERENCES prism_versions (tenant_id, prism_id, version) ON DELETE CASCADE,
  CONSTRAINT fk_prism_motion_proposals_accepted_version
    FOREIGN KEY (tenant_id, prism_id, accepted_version)
    REFERENCES prism_versions (tenant_id, prism_id, version)
    ON DELETE SET NULL (accepted_version)
);

CREATE INDEX IF NOT EXISTS idx_prism_motion_proposals_prism_created
  ON prism_motion_proposals (tenant_id, prism_id, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_prism_motion_proposals_expires
  ON prism_motion_proposals (tenant_id, expires_at);

CREATE TABLE IF NOT EXISTS prism_motion_proposal_roots (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  proposal_id UUID NOT NULL,
  root_id UUID NOT NULL,
  base_version INTEGER NOT NULL CHECK (base_version > 0),
  thread_revision INTEGER NOT NULL CHECK (thread_revision > 0),
  placement_revision INTEGER NOT NULL CHECK (placement_revision > 0),
  outcome TEXT CHECK (outcome IS NULL OR outcome IN ('addressed', 'clarify', 'conflict', 'unsupported')),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, proposal_id, root_id),
  CONSTRAINT fk_prism_motion_proposal_roots_proposal
    FOREIGN KEY (tenant_id, prism_id, proposal_id)
    REFERENCES prism_motion_proposals (tenant_id, prism_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_prism_motion_proposal_roots_comment
    FOREIGN KEY (tenant_id, prism_id, root_id)
    REFERENCES prism_comments (tenant_id, prism_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_prism_motion_proposal_roots_version
    FOREIGN KEY (tenant_id, prism_id, base_version)
    REFERENCES prism_versions (tenant_id, prism_id, version) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_prism_motion_proposal_roots_proposal
  ON prism_motion_proposal_roots (tenant_id, prism_id, proposal_id);

ALTER TABLE prism_motion_proposals ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_motion_proposals FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_motion_proposals_isolation ON prism_motion_proposals;
CREATE POLICY prism_motion_proposals_isolation ON prism_motion_proposals
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_proposals_maintenance ON prism_motion_proposals;
CREATE POLICY prism_motion_proposals_maintenance ON prism_motion_proposals
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_proposals_definer ON prism_motion_proposals;
CREATE POLICY prism_motion_proposals_definer ON prism_motion_proposals
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_proposals TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE prism_motion_proposals TO rantai_maintenance;

ALTER TABLE prism_motion_proposal_roots ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_motion_proposal_roots FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_motion_proposal_roots_isolation ON prism_motion_proposal_roots;
CREATE POLICY prism_motion_proposal_roots_isolation ON prism_motion_proposal_roots
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_proposal_roots_maintenance ON prism_motion_proposal_roots;
CREATE POLICY prism_motion_proposal_roots_maintenance ON prism_motion_proposal_roots
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_proposal_roots_definer ON prism_motion_proposal_roots;
CREATE POLICY prism_motion_proposal_roots_definer ON prism_motion_proposal_roots
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_proposal_roots TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE prism_motion_proposal_roots TO rantai_maintenance;
