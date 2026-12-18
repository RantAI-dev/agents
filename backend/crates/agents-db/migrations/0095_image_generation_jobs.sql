-- P1 image-generation proposals, single-use quotes, durable jobs and the private generated-asset
-- stub boundary. All tables are tenant-isolated with FORCE RLS.

ALTER TABLE usage_events DROP CONSTRAINT IF EXISTS usage_events_purpose_check;
ALTER TABLE usage_events ADD CONSTRAINT usage_events_purpose_check
  CHECK (purpose IN (
    'chat', 'decision', 'guard', 'memory', 'draft', 'eval', 'agent_test',
    'prism_repair', 'prism_motion_proposal', 'prism_motion_storyboard', 'image_generation'
  ));

CREATE TABLE IF NOT EXISTS image_generation_proposals (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  actor_user_id UUID NOT NULL REFERENCES users(id),
  chat_id UUID NOT NULL,
  tool_call_id TEXT,
  state TEXT NOT NULL DEFAULT 'proposed'
    CHECK (state IN ('proposed', 'approved', 'consumed', 'expired', 'declined')),
  purpose TEXT NOT NULL,
  prompt TEXT NOT NULL,
  aspect_ratio TEXT NOT NULL,
  placement TEXT,
  reference_handles_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  model_key TEXT NOT NULL REFERENCES image_models(key),
  settings_json JSONB NOT NULL DEFAULT '{}'::jsonb,
  request_fingerprint BYTEA NOT NULL,
  expires_at TIMESTAMPTZ NOT NULL,
  approved_at TIMESTAMPTZ,
  approved_by_job_id UUID,
  declined_at TIMESTAMPTZ,
  declined_reason TEXT CHECK (
    declined_reason IS NULL OR declined_reason IN ('use_existing', 'skip')
  ),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_image_generation_proposals_chat
    FOREIGN KEY (tenant_id, chat_id)
    REFERENCES chat_sessions(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_image_generation_proposals_chat
  ON image_generation_proposals (tenant_id, chat_id, created_at DESC);

ALTER TABLE image_generation_proposals ENABLE ROW LEVEL SECURITY;
ALTER TABLE image_generation_proposals FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS image_generation_proposals_isolation ON image_generation_proposals;
CREATE POLICY image_generation_proposals_isolation ON image_generation_proposals
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS image_generation_proposals_maintenance ON image_generation_proposals;
CREATE POLICY image_generation_proposals_maintenance ON image_generation_proposals
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE image_generation_proposals TO rantai_app;
GRANT SELECT, UPDATE ON TABLE image_generation_proposals TO rantai_maintenance;

CREATE TABLE IF NOT EXISTS image_generation_quotes (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  proposal_id UUID NOT NULL,
  revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
  model_key TEXT NOT NULL REFERENCES image_models(key),
  aspect_ratio TEXT NOT NULL,
  settings_json JSONB NOT NULL DEFAULT '{}'::jsonb,
  canonical_request_json JSONB NOT NULL,
  canonical_fingerprint BYTEA NOT NULL,
  rate_id UUID NOT NULL REFERENCES image_model_rates(id),
  rate_revision BIGINT NOT NULL CHECK (rate_revision > 0),
  price_basis TEXT NOT NULL CHECK (price_basis IN ('per_image_size_tier', 'per_output_token')),
  quoted_max_credits BIGINT NOT NULL CHECK (quoted_max_credits >= 0),
  expires_at TIMESTAMPTZ NOT NULL,
  superseded_at TIMESTAMPTZ,
  consumed_by_job_id UUID,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_image_generation_quotes_proposal
    FOREIGN KEY (tenant_id, proposal_id)
    REFERENCES image_generation_proposals(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_image_generation_quotes_proposal
  ON image_generation_quotes (tenant_id, proposal_id, revision DESC);

ALTER TABLE image_generation_quotes ENABLE ROW LEVEL SECURITY;
ALTER TABLE image_generation_quotes FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS image_generation_quotes_isolation ON image_generation_quotes;
CREATE POLICY image_generation_quotes_isolation ON image_generation_quotes
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS image_generation_quotes_maintenance ON image_generation_quotes;
CREATE POLICY image_generation_quotes_maintenance ON image_generation_quotes
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
GRANT SELECT, INSERT, UPDATE ON TABLE image_generation_quotes TO rantai_app;
GRANT SELECT ON TABLE image_generation_quotes TO rantai_maintenance;

CREATE TABLE IF NOT EXISTS image_generation_jobs (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  actor_user_id UUID NOT NULL REFERENCES users(id),
  chat_id UUID NOT NULL,
  proposal_id UUID NOT NULL,
  quote_id UUID NOT NULL,
  apply_on_success BOOLEAN NOT NULL DEFAULT false,
  status TEXT NOT NULL DEFAULT 'queued'
    CHECK (status IN ('queued', 'running', 'succeeded', 'failed', 'cancelled')),
  model_key TEXT NOT NULL REFERENCES image_models(key),
  aspect_ratio TEXT NOT NULL,
  settings_json JSONB NOT NULL,
  prompt TEXT NOT NULL,
  purpose TEXT NOT NULL,
  placement TEXT,
  reference_handles_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  reference_digests_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  request_fingerprint BYTEA NOT NULL,
  provider_adapter TEXT NOT NULL,
  provider_model TEXT NOT NULL,
  max_credits BIGINT NOT NULL CHECK (max_credits >= 0),
  reserved_credits BIGINT NOT NULL DEFAULT 0 CHECK (reserved_credits >= 0),
  charged_credits BIGINT CHECK (charged_credits IS NULL OR charged_credits >= 0),
  reservation_debits_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  reservation_status TEXT NOT NULL DEFAULT 'none'
    CHECK (reservation_status IN ('none', 'reserved', 'settled', 'released')),
  reservation_id UUID,
  rate_id UUID NOT NULL REFERENCES image_model_rates(id),
  rate_revision BIGINT NOT NULL CHECK (rate_revision > 0),
  price_basis TEXT NOT NULL CHECK (price_basis IN ('per_image_size_tier', 'per_output_token')),
  per_image_credits_json JSONB,
  per_output_token_micro_credits BIGINT,
  worst_case_output_tokens BIGINT,
  reported_usage_json JSONB NOT NULL DEFAULT '{}'::jsonb,
  provider_task_id TEXT,
  provider_state TEXT NOT NULL DEFAULT 'pending'
    CHECK (provider_state IN (
      'pending', 'dispatched', 'submitted', 'completed', 'ambiguous', 'quarantined'
    )),
  dispatch_started_at TIMESTAMPTZ,
  reconcile_deadline TIMESTAMPTZ,
  lease_until TIMESTAMPTZ,
  claim_token UUID,
  attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
  claimed_at TIMESTAMPTZ,
  next_poll_at TIMESTAMPTZ,
  output_asset_id UUID,
  output_mime TEXT,
  output_sha256 TEXT,
  provider_cost_review BOOLEAN NOT NULL DEFAULT false,
  error_code TEXT,
  error_message TEXT,
  completed_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, proposal_id),
  CONSTRAINT fk_image_generation_jobs_chat
    FOREIGN KEY (tenant_id, chat_id)
    REFERENCES chat_sessions(tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_image_generation_jobs_proposal
    FOREIGN KEY (tenant_id, proposal_id)
    REFERENCES image_generation_proposals(tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_image_generation_jobs_quote
    FOREIGN KEY (tenant_id, quote_id)
    REFERENCES image_generation_quotes(tenant_id, id)
);

CREATE INDEX IF NOT EXISTS idx_image_generation_jobs_due
  ON image_generation_jobs (tenant_id, status, lease_until, next_poll_at, created_at);
CREATE INDEX IF NOT EXISTS idx_image_generation_jobs_chat
  ON image_generation_jobs (tenant_id, chat_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_image_generation_jobs_actor
  ON image_generation_jobs (tenant_id, actor_user_id, created_at DESC);

ALTER TABLE image_generation_jobs ENABLE ROW LEVEL SECURITY;
ALTER TABLE image_generation_jobs FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS image_generation_jobs_isolation ON image_generation_jobs;
CREATE POLICY image_generation_jobs_isolation ON image_generation_jobs
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS image_generation_jobs_maintenance ON image_generation_jobs;
CREATE POLICY image_generation_jobs_maintenance ON image_generation_jobs
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS image_generation_jobs_definer_due ON image_generation_jobs;
CREATE POLICY image_generation_jobs_definer_due ON image_generation_jobs
  FOR SELECT TO rantai_migrator
  USING (true);
GRANT SELECT, INSERT, UPDATE ON TABLE image_generation_jobs TO rantai_app;
GRANT SELECT, UPDATE ON TABLE image_generation_jobs TO rantai_maintenance;

ALTER TABLE image_generation_quotes
  ADD CONSTRAINT fk_image_generation_quotes_job
  FOREIGN KEY (tenant_id, consumed_by_job_id)
  REFERENCES image_generation_jobs(tenant_id, id);
ALTER TABLE image_generation_proposals
  ADD CONSTRAINT fk_image_generation_proposals_job
  FOREIGN KEY (tenant_id, approved_by_job_id)
  REFERENCES image_generation_jobs(tenant_id, id);

-- join point for feat/assets-service: the real slice replaces this private stub with assets rows.
CREATE TABLE IF NOT EXISTS image_generation_stub_assets (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  actor_user_id UUID NOT NULL REFERENCES users(id),
  chat_id UUID NOT NULL,
  mime_type TEXT NOT NULL,
  byte_size BIGINT NOT NULL CHECK (byte_size >= 0),
  sha256 TEXT NOT NULL,
  bytes BYTEA NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_image_generation_stub_assets_chat
    FOREIGN KEY (tenant_id, chat_id)
    REFERENCES chat_sessions(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE image_generation_stub_assets ENABLE ROW LEVEL SECURITY;
ALTER TABLE image_generation_stub_assets FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS image_generation_stub_assets_isolation ON image_generation_stub_assets;
CREATE POLICY image_generation_stub_assets_isolation ON image_generation_stub_assets
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS image_generation_stub_assets_maintenance ON image_generation_stub_assets;
CREATE POLICY image_generation_stub_assets_maintenance ON image_generation_stub_assets
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
GRANT SELECT, INSERT, DELETE ON TABLE image_generation_stub_assets TO rantai_app;
GRANT SELECT, DELETE ON TABLE image_generation_stub_assets TO rantai_maintenance;

CREATE OR REPLACE FUNCTION image_generation_due_tenants()
RETURNS SETOF uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  SELECT DISTINCT tenant_id
  FROM public.image_generation_jobs
  WHERE (status = 'queued'
         AND (next_poll_at IS NULL OR next_poll_at <= now()))
     OR (status = 'running'
         AND provider_state = 'ambiguous'
         AND reconcile_deadline IS NOT NULL
         AND reconcile_deadline <= now())
     OR (status = 'running'
         AND provider_state IN ('pending', 'dispatched', 'submitted')
         AND (lease_until IS NULL OR lease_until <= now())
         AND (next_poll_at IS NULL OR next_poll_at <= now()))
  ORDER BY tenant_id
$$;

REVOKE ALL ON FUNCTION image_generation_due_tenants() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION image_generation_due_tenants() TO rantai_app, rantai_maintenance;
