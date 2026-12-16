-- Motion derived artifacts: normalized stills and the poster of one immutable version.
-- Artifacts are replaceable, content-addressed caches under the tenant prefix; rows only record
-- the hashes and render state so a failed or skipped render is never reported as ready.

CREATE TABLE IF NOT EXISTS prism_motion_artifacts (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  version INTEGER NOT NULL CHECK (version > 0),
  state TEXT NOT NULL DEFAULT 'pending'
    CHECK (state IN ('pending', 'rendering', 'ready', 'failed', 'unavailable')),
  source_sha256 TEXT NOT NULL,
  build_key TEXT,
  poster_sha256 TEXT,
  poster_width INTEGER CHECK (poster_width IS NULL OR poster_width > 0),
  poster_height INTEGER CHECK (poster_height IS NULL OR poster_height > 0),
  engine_fingerprint TEXT NOT NULL,
  error_code TEXT,
  attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
  claimed_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, prism_id, version),
  CONSTRAINT fk_prism_motion_artifacts_version
    FOREIGN KEY (tenant_id, prism_id, version)
    REFERENCES prism_versions (tenant_id, prism_id, version) ON DELETE CASCADE,
  CONSTRAINT ck_prism_motion_artifacts_ready
    CHECK ((state = 'ready') = (poster_sha256 IS NOT NULL))
);

CREATE INDEX IF NOT EXISTS idx_prism_motion_artifacts_state
  ON prism_motion_artifacts (tenant_id, state, updated_at);

ALTER TABLE prism_motion_artifacts ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_motion_artifacts FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_motion_artifacts_isolation ON prism_motion_artifacts;
CREATE POLICY prism_motion_artifacts_isolation ON prism_motion_artifacts
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_artifacts_maintenance ON prism_motion_artifacts;
CREATE POLICY prism_motion_artifacts_maintenance ON prism_motion_artifacts
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_artifacts_definer ON prism_motion_artifacts;
CREATE POLICY prism_motion_artifacts_definer ON prism_motion_artifacts
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_artifacts TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE prism_motion_artifacts TO rantai_maintenance;

CREATE TABLE IF NOT EXISTS prism_motion_stills (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  version INTEGER NOT NULL CHECK (version > 0),
  asset_id TEXT NOT NULL,
  source_sha256 TEXT NOT NULL,
  sha256 TEXT NOT NULL,
  width INTEGER NOT NULL CHECK (width > 0),
  height INTEGER NOT NULL CHECK (height > 0),
  byte_size BIGINT NOT NULL CHECK (byte_size >= 0),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, prism_id, version, asset_id),
  CONSTRAINT fk_prism_motion_stills_version
    FOREIGN KEY (tenant_id, prism_id, version)
    REFERENCES prism_versions (tenant_id, prism_id, version) ON DELETE CASCADE
);

ALTER TABLE prism_motion_stills ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_motion_stills FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_motion_stills_isolation ON prism_motion_stills;
CREATE POLICY prism_motion_stills_isolation ON prism_motion_stills
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_stills_maintenance ON prism_motion_stills;
CREATE POLICY prism_motion_stills_maintenance ON prism_motion_stills
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_stills_definer ON prism_motion_stills;
CREATE POLICY prism_motion_stills_definer ON prism_motion_stills
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_stills TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE prism_motion_stills TO rantai_maintenance;
