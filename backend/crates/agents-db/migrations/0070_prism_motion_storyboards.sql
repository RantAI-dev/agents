-- Motion storyboards (§3 creation checkpoint) and normalized proposal-candidate stills (§6).
-- Every new table has composite tenant keys, forced RLS and maintenance grants for recovery.

ALTER TABLE usage_events DROP CONSTRAINT IF EXISTS usage_events_purpose_check;
ALTER TABLE usage_events ADD CONSTRAINT usage_events_purpose_check
  CHECK (purpose IN ('chat', 'decision', 'guard', 'memory', 'draft', 'eval', 'agent_test',
                      'prism_repair', 'prism_motion_proposal', 'prism_motion_storyboard'));

CREATE TABLE IF NOT EXISTS prism_motion_storyboards (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  chat_id UUID NOT NULL,
  message_id UUID NOT NULL,
  ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
  owner_user_id UUID NOT NULL REFERENCES users(id),
  title TEXT NOT NULL CHECK (char_length(title) BETWEEN 1 AND 200),
  shots_json JSONB NOT NULL,
  audio_json JSONB NOT NULL,
  assumptions_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  design_system_id UUID,
  design_snapshot_json JSONB,
  model TEXT,
  state TEXT NOT NULL DEFAULT 'draft'
    CHECK (state IN ('draft', 'building', 'ready', 'failed')),
  revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
  created_prism_id UUID,
  created_version INTEGER CHECK (created_version IS NULL OR created_version > 0),
  error_code TEXT,
  diagnostics_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
  claimed_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, chat_id, message_id, ordinal),
  CONSTRAINT ck_prism_motion_storyboards_created
    CHECK ((created_prism_id IS NULL) = (created_version IS NULL)),
  CONSTRAINT fk_prism_motion_storyboards_chat
    FOREIGN KEY (tenant_id, chat_id) REFERENCES chat_sessions (tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_prism_motion_storyboards_message
    FOREIGN KEY (tenant_id, message_id) REFERENCES chat_messages (tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_prism_motion_storyboards_design
    FOREIGN KEY (tenant_id, design_system_id) REFERENCES design_systems (tenant_id, id)
    ON DELETE SET NULL (design_system_id),
  CONSTRAINT fk_prism_motion_storyboards_created_version
    FOREIGN KEY (tenant_id, created_prism_id, created_version)
    REFERENCES prism_versions (tenant_id, prism_id, version)
    ON DELETE SET NULL (created_prism_id, created_version)
);

CREATE INDEX IF NOT EXISTS idx_prism_motion_storyboards_chat
  ON prism_motion_storyboards (tenant_id, chat_id, id DESC);

CREATE INDEX IF NOT EXISTS idx_prism_motion_storyboards_recovery
  ON prism_motion_storyboards (tenant_id, updated_at)
  WHERE state = 'building';

ALTER TABLE prism_motion_storyboards ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_motion_storyboards FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_motion_storyboards_isolation ON prism_motion_storyboards;
CREATE POLICY prism_motion_storyboards_isolation ON prism_motion_storyboards
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_storyboards_maintenance ON prism_motion_storyboards;
CREATE POLICY prism_motion_storyboards_maintenance ON prism_motion_storyboards
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_storyboards_definer ON prism_motion_storyboards;
CREATE POLICY prism_motion_storyboards_definer ON prism_motion_storyboards
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_storyboards TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE prism_motion_storyboards TO rantai_maintenance;

-- Proposal candidate artifacts: normalized stills for the After view, keyed by proposal.
CREATE TABLE IF NOT EXISTS prism_motion_proposal_artifacts (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  proposal_id UUID NOT NULL,
  state TEXT NOT NULL DEFAULT 'pending'
    CHECK (state IN ('pending', 'rendering', 'ready', 'failed', 'unavailable')),
  source_sha256 TEXT NOT NULL,
  engine_fingerprint TEXT NOT NULL,
  error_code TEXT,
  attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
  claimed_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, prism_id, proposal_id),
  CONSTRAINT fk_prism_motion_proposal_artifacts_proposal
    FOREIGN KEY (tenant_id, prism_id, proposal_id)
    REFERENCES prism_motion_proposals (tenant_id, prism_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_prism_motion_proposal_artifacts_state
  ON prism_motion_proposal_artifacts (tenant_id, state, updated_at);

ALTER TABLE prism_motion_proposal_artifacts ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_motion_proposal_artifacts FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_motion_proposal_artifacts_isolation ON prism_motion_proposal_artifacts;
CREATE POLICY prism_motion_proposal_artifacts_isolation ON prism_motion_proposal_artifacts
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_proposal_artifacts_maintenance ON prism_motion_proposal_artifacts;
CREATE POLICY prism_motion_proposal_artifacts_maintenance ON prism_motion_proposal_artifacts
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_proposal_artifacts_definer ON prism_motion_proposal_artifacts;
CREATE POLICY prism_motion_proposal_artifacts_definer ON prism_motion_proposal_artifacts
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_proposal_artifacts TO rantai_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_proposal_artifacts TO rantai_maintenance;

CREATE TABLE IF NOT EXISTS prism_motion_proposal_stills (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  proposal_id UUID NOT NULL,
  asset_id TEXT NOT NULL,
  source_sha256 TEXT NOT NULL,
  sha256 TEXT NOT NULL,
  width INTEGER NOT NULL CHECK (width > 0),
  height INTEGER NOT NULL CHECK (height > 0),
  byte_size BIGINT NOT NULL CHECK (byte_size >= 0),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, prism_id, proposal_id, asset_id),
  CONSTRAINT fk_prism_motion_proposal_stills_artifact
    FOREIGN KEY (tenant_id, prism_id, proposal_id)
    REFERENCES prism_motion_proposal_artifacts (tenant_id, prism_id, proposal_id)
    ON DELETE CASCADE
);

ALTER TABLE prism_motion_proposal_stills ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_motion_proposal_stills FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_motion_proposal_stills_isolation ON prism_motion_proposal_stills;
CREATE POLICY prism_motion_proposal_stills_isolation ON prism_motion_proposal_stills
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_proposal_stills_maintenance ON prism_motion_proposal_stills;
CREATE POLICY prism_motion_proposal_stills_maintenance ON prism_motion_proposal_stills
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_proposal_stills_definer ON prism_motion_proposal_stills;
CREATE POLICY prism_motion_proposal_stills_definer ON prism_motion_proposal_stills
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_proposal_stills TO rantai_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_proposal_stills TO rantai_maintenance;

-- Worker-side storyboard recovery completes a claimed build, so it needs the same inserts the
-- API's fast path makes (no delete on shared Prism rows). Asset metadata reads use the columns
-- listed here; the earlier maintenance grants stay additive.
GRANT INSERT ON TABLE prisms, prism_versions TO rantai_maintenance;
GRANT SELECT, INSERT, UPDATE ON TABLE resource_grants TO rantai_maintenance;
GRANT SELECT (tenant_id, id, filename, mime_type, byte_size, sha256) ON TABLE chat_attachments
  TO rantai_maintenance;
