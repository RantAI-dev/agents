-- Motion MP4 export jobs: immutable input identity, fenced leases, per-user requests and usage (§6, §7).
-- One logical export exists per active or verified input identity; failed/cancelled jobs release it.

CREATE TABLE IF NOT EXISTS prism_motion_exports (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  version INTEGER NOT NULL CHECK (version > 0),
  requester_user_id UUID NOT NULL REFERENCES users(id),
  request_id TEXT NOT NULL,
  format TEXT NOT NULL DEFAULT 'mp4' CHECK (format = 'mp4'),
  profile TEXT NOT NULL CHECK (profile IN ('proof720', 'delivery1080')),
  audio_config TEXT NOT NULL DEFAULT 'none',
  audio_object_key TEXT,
  audio_mime TEXT,
  audio_byte_size BIGINT CHECK (audio_byte_size IS NULL OR audio_byte_size >= 0),
  audio_sha256 TEXT,
  manifest_sha256 TEXT NOT NULL,
  build_key TEXT NOT NULL,
  engine_fingerprint TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'queued'
    CHECK (status IN ('queued', 'running', 'succeeded', 'failed', 'cancelled')),
  stage TEXT CHECK (stage IS NULL OR stage IN ('preparing', 'rendering', 'encoding', 'verifying')),
  cancel_requested BOOLEAN NOT NULL DEFAULT false,
  attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
  total_frames INTEGER NOT NULL CHECK (total_frames > 0),
  completed_frames INTEGER NOT NULL DEFAULT 0
    CHECK (completed_frames >= 0 AND completed_frames <= total_frames),
  lease_token UUID,
  lease_expires_at TIMESTAMPTZ,
  heartbeat_at TIMESTAMPTZ,
  run_after TIMESTAMPTZ NOT NULL DEFAULT now(),
  error_code TEXT,
  error_reason TEXT,
  verification_json JSONB,
  output_object_key TEXT,
  output_sha256 TEXT,
  output_bytes BIGINT CHECK (output_bytes IS NULL OR output_bytes > 0),
  output_duration_ms BIGINT CHECK (output_duration_ms IS NULL OR output_duration_ms > 0),
  expires_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  started_at TIMESTAMPTZ,
  completed_at TIMESTAMPTZ,
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, prism_id, id),
  CONSTRAINT fk_prism_motion_exports_prism
    FOREIGN KEY (tenant_id, prism_id)
    REFERENCES prisms (tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_prism_motion_exports_version
    FOREIGN KEY (tenant_id, prism_id, version)
    REFERENCES prism_versions (tenant_id, prism_id, version) ON DELETE CASCADE,
  CONSTRAINT ck_prism_motion_exports_audio
    CHECK ((audio_config = 'none') = (audio_object_key IS NULL)),
  CONSTRAINT ck_prism_motion_exports_stage
    CHECK ((status = 'running') = (stage IS NOT NULL)),
  CONSTRAINT ck_prism_motion_exports_lease
    CHECK ((status = 'running') = (lease_token IS NOT NULL)),
  CONSTRAINT ck_prism_motion_exports_ready
    CHECK ((status = 'succeeded') = (
      output_object_key IS NOT NULL AND output_sha256 IS NOT NULL
      AND output_bytes IS NOT NULL AND output_duration_ms IS NOT NULL
    )),
  CONSTRAINT ck_prism_motion_exports_error
    CHECK ((status = 'failed') = (error_code IS NOT NULL AND error_reason IS NOT NULL))
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_prism_motion_exports_logical
  ON prism_motion_exports
    (tenant_id, prism_id, version, manifest_sha256, build_key, engine_fingerprint, profile, audio_config)
  WHERE status IN ('queued', 'running', 'succeeded');

CREATE INDEX IF NOT EXISTS idx_prism_motion_exports_claim
  ON prism_motion_exports (tenant_id, status, run_after, created_at, id);
CREATE INDEX IF NOT EXISTS idx_prism_motion_exports_prism_created
  ON prism_motion_exports (tenant_id, prism_id, created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_prism_motion_exports_lease
  ON prism_motion_exports (tenant_id, lease_expires_at)
  WHERE status = 'running';

ALTER TABLE prism_motion_exports ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_motion_exports FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_motion_exports_isolation ON prism_motion_exports;
CREATE POLICY prism_motion_exports_isolation ON prism_motion_exports
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_exports_maintenance ON prism_motion_exports;
CREATE POLICY prism_motion_exports_maintenance ON prism_motion_exports
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_exports_definer ON prism_motion_exports;
CREATE POLICY prism_motion_exports_definer ON prism_motion_exports
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_exports TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE prism_motion_exports TO rantai_maintenance;

CREATE TABLE IF NOT EXISTS prism_motion_export_requests (
  tenant_id UUID NOT NULL,
  prism_id UUID NOT NULL,
  export_id UUID NOT NULL,
  requester_user_id UUID NOT NULL REFERENCES users(id),
  cancelled_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, export_id, requester_user_id),
  CONSTRAINT fk_prism_motion_export_requests_export
    FOREIGN KEY (tenant_id, prism_id, export_id)
    REFERENCES prism_motion_exports (tenant_id, prism_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_prism_motion_export_requests_user
  ON prism_motion_export_requests (tenant_id, requester_user_id, created_at DESC);

ALTER TABLE prism_motion_export_requests ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_motion_export_requests FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_motion_export_requests_isolation ON prism_motion_export_requests;
CREATE POLICY prism_motion_export_requests_isolation ON prism_motion_export_requests
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_export_requests_maintenance ON prism_motion_export_requests;
CREATE POLICY prism_motion_export_requests_maintenance ON prism_motion_export_requests
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_export_requests_definer ON prism_motion_export_requests;
CREATE POLICY prism_motion_export_requests_definer ON prism_motion_export_requests
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_export_requests TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE prism_motion_export_requests TO rantai_maintenance;

CREATE TABLE IF NOT EXISTS prism_motion_export_usage (
  tenant_id UUID NOT NULL,
  export_id UUID NOT NULL,
  prism_id UUID NOT NULL,
  version INTEGER NOT NULL CHECK (version > 0),
  profile TEXT NOT NULL CHECK (profile IN ('proof720', 'delivery1080')),
  audio_config TEXT NOT NULL,
  manifest_sha256 TEXT NOT NULL,
  build_key TEXT NOT NULL,
  engine_fingerprint TEXT NOT NULL,
  render_ms BIGINT NOT NULL CHECK (render_ms >= 0),
  render_seconds BIGINT NOT NULL CHECK (render_seconds >= 0),
  output_bytes BIGINT NOT NULL CHECK (output_bytes >= 0),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, export_id),
  CONSTRAINT uq_prism_motion_export_usage_logical
    UNIQUE (tenant_id, prism_id, version, manifest_sha256, build_key, engine_fingerprint, profile, audio_config),
  CONSTRAINT fk_prism_motion_export_usage_export
    FOREIGN KEY (tenant_id, prism_id, export_id)
    REFERENCES prism_motion_exports (tenant_id, prism_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_prism_motion_export_usage_version
    FOREIGN KEY (tenant_id, prism_id, version)
    REFERENCES prism_versions (tenant_id, prism_id, version) ON DELETE CASCADE
);

ALTER TABLE prism_motion_export_usage ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_motion_export_usage FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_motion_export_usage_isolation ON prism_motion_export_usage;
CREATE POLICY prism_motion_export_usage_isolation ON prism_motion_export_usage
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_export_usage_maintenance ON prism_motion_export_usage;
CREATE POLICY prism_motion_export_usage_maintenance ON prism_motion_export_usage
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_export_usage_definer ON prism_motion_export_usage;
CREATE POLICY prism_motion_export_usage_definer ON prism_motion_export_usage
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_export_usage TO rantai_app;
GRANT SELECT, INSERT, DELETE ON TABLE prism_motion_export_usage TO rantai_maintenance;
