-- RantAI Agents v2 — M3/M4/M5/M6 Agents, MCP, Pipelines, KB Refs, Prisms, Billing, ISO Governance,
-- Push Devices, and Fair SKIP LOCKED Jobs Queue.

-- =============================================================================
-- 1. Agents (with ISO 42001 Risk Inventory + Auto-Routing halfvec), API Keys & Pipelines
-- =============================================================================
CREATE TABLE agents (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  owner_user_id UUID NOT NULL REFERENCES users(id),
  approved_by UUID REFERENCES users(id),
  name TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  intended_purpose TEXT NOT NULL DEFAULT '',
  risk_tier TEXT NOT NULL DEFAULT 'low' CHECK (risk_tier IN ('low', 'medium', 'high')),
  system_prompt TEXT NOT NULL DEFAULT '',
  card_vec HALFVEC(1536),
  version INTEGER NOT NULL DEFAULT 1,
  deleted_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

CREATE INDEX idx_agents_tenant_active ON agents (tenant_id, id DESC) WHERE deleted_at IS NULL;
CREATE INDEX idx_agents_card_vec ON agents USING hnsw (card_vec halfvec_cosine_ops)
  WHERE deleted_at IS NULL AND card_vec IS NOT NULL;

ALTER TABLE agents ENABLE ROW LEVEL SECURITY;
ALTER TABLE agents FORCE ROW LEVEL SECURITY;
CREATE POLICY agents_isolation ON agents
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE agent_api_keys (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  agent_id UUID NOT NULL,
  key_prefix TEXT NOT NULL,
  key_hash BYTEA NOT NULL UNIQUE,
  revoked_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_agent_api_keys_agent
    FOREIGN KEY (tenant_id, agent_id) REFERENCES agents(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE agent_api_keys ENABLE ROW LEVEL SECURITY;
ALTER TABLE agent_api_keys FORCE ROW LEVEL SECURITY;
CREATE POLICY agent_api_keys_isolation ON agent_api_keys
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- =============================================================================
-- 2. Hardened MCP Servers, Pinned Tools & Envelope-Encrypted Connections
-- =============================================================================
CREATE TABLE mcp_servers (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  name TEXT NOT NULL,
  endpoint_url TEXT NOT NULL,
  credential_mode TEXT NOT NULL CHECK (credential_mode IN ('personal', 'shared_individual', 'tenant_service')),
  is_enabled BOOLEAN NOT NULL DEFAULT true,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

ALTER TABLE mcp_servers ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_servers FORCE ROW LEVEL SECURITY;
CREATE POLICY mcp_servers_isolation ON mcp_servers
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE mcp_tools (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  server_id UUID NOT NULL,
  tool_name TEXT NOT NULL,
  schema_sha256 TEXT NOT NULL,
  pinned_params JSONB NOT NULL DEFAULT '{}'::jsonb,
  is_delegated_enabled BOOLEAN NOT NULL DEFAULT false,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, server_id, tool_name),
  CONSTRAINT fk_mcp_tools_server
    FOREIGN KEY (tenant_id, server_id) REFERENCES mcp_servers(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE mcp_tools ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_tools FORCE ROW LEVEL SECURITY;
CREATE POLICY mcp_tools_isolation ON mcp_tools
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE mcp_connections (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  server_id UUID NOT NULL,
  user_id UUID REFERENCES users(id),
  credential_envelope JSONB NOT NULL,
  credential_version INTEGER NOT NULL DEFAULT 1,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_mcp_connections_server
    FOREIGN KEY (tenant_id, server_id) REFERENCES mcp_servers(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE mcp_connections ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_connections FORCE ROW LEVEL SECURITY;
CREATE POLICY mcp_connections_isolation ON mcp_connections
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- =============================================================================
-- 3. Knowledge Base References (delegating heavy RAG to `rantai-kb`)
-- =============================================================================
CREATE TABLE knowledge_base_refs (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  external_kb_id TEXT NOT NULL,
  name TEXT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, external_kb_id)
);

ALTER TABLE knowledge_base_refs ENABLE ROW LEVEL SECURITY;
ALTER TABLE knowledge_base_refs FORCE ROW LEVEL SECURITY;
CREATE POLICY knowledge_base_refs_isolation ON knowledge_base_refs
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- =============================================================================
-- 4. Prisms, Immutable Versions, Design Systems & 256-bit Public Links
-- =============================================================================
CREATE TABLE design_systems (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  name TEXT NOT NULL,
  tokens_json JSONB NOT NULL,
  design_rules_md TEXT NOT NULL DEFAULT '',
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

ALTER TABLE design_systems ENABLE ROW LEVEL SECURITY;
ALTER TABLE design_systems FORCE ROW LEVEL SECURITY;
CREATE POLICY design_systems_isolation ON design_systems
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE prisms (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  owner_user_id UUID NOT NULL REFERENCES users(id),
  kind TEXT NOT NULL CHECK (kind IN ('html', 'react', 'markdown', 'mermaid', 'svg', 'deck', 'code')),
  title TEXT NOT NULL,
  design_system_id UUID,
  latest_version INTEGER NOT NULL DEFAULT 1,
  deleted_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_prisms_design_system
    FOREIGN KEY (tenant_id, design_system_id) REFERENCES design_systems(tenant_id, id) ON DELETE SET NULL
);

ALTER TABLE prisms ENABLE ROW LEVEL SECURITY;
ALTER TABLE prisms FORCE ROW LEVEL SECURITY;
CREATE POLICY prisms_isolation ON prisms
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE prism_versions (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  version INTEGER NOT NULL CHECK (version > 0),
  manifest_object_key TEXT NOT NULL,
  content_sha256 TEXT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, prism_id, version),
  CONSTRAINT fk_prism_versions_prism
    FOREIGN KEY (tenant_id, prism_id) REFERENCES prisms(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE prism_versions ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_versions FORCE ROW LEVEL SECURITY;
CREATE POLICY prism_versions_isolation ON prism_versions
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE prism_public_links (
  token_hash BYTEA PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  version INTEGER NOT NULL,
  expires_at TIMESTAMPTZ,
  revoked_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  CONSTRAINT fk_prism_public_links_prism
    FOREIGN KEY (tenant_id, prism_id) REFERENCES prisms(tenant_id, id) ON DELETE CASCADE
);

-- =============================================================================
-- 5. Immutable Accounting, Monthly Partitioned Usage Events (NO Default Partition), Multi-Bucket Billing
-- =============================================================================
CREATE OR REPLACE FUNCTION forbid_append_only_mutation() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
  RAISE EXCEPTION '% is append-only', TG_TABLE_NAME;
END;
$$;

CREATE TABLE model_pricing_rates (
  id UUID PRIMARY KEY,
  provider_family TEXT NOT NULL,
  catalog_model TEXT NOT NULL,
  input_micro_usd_per_1m BIGINT NOT NULL CHECK (input_micro_usd_per_1m >= 0),
  output_micro_usd_per_1m BIGINT NOT NULL CHECK (output_micro_usd_per_1m >= 0),
  effective_from TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TRIGGER trg_model_pricing_rates_immutable
  BEFORE UPDATE OR DELETE ON model_pricing_rates
  FOR EACH ROW EXECUTE FUNCTION forbid_append_only_mutation();

CREATE TABLE fx_rates (
  id UUID PRIMARY KEY,
  base_currency TEXT NOT NULL,
  quote_currency TEXT NOT NULL,
  rate_idr_per_usd INTEGER NOT NULL CHECK (rate_idr_per_usd > 0),
  effective_from TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TRIGGER trg_fx_rates_immutable
  BEFORE UPDATE OR DELETE ON fx_rates
  FOR EACH ROW EXECUTE FUNCTION forbid_append_only_mutation();

-- Zero-PII opaque-UUID usage_events partitioned by month (NO default partition per blueprint §6.2)
CREATE TABLE usage_events (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL,
  user_id UUID NOT NULL,
  run_id UUID,
  provider_family TEXT NOT NULL,
  catalog_model TEXT NOT NULL,
  input_tokens BIGINT NOT NULL DEFAULT 0,
  cache_read_tokens BIGINT NOT NULL DEFAULT 0,
  output_tokens BIGINT NOT NULL DEFAULT 0,
  reasoning_tokens BIGINT NOT NULL DEFAULT 0,
  cost_micro_usd BIGINT NOT NULL DEFAULT 0,
  occurred_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, occurred_at, id)
) PARTITION BY RANGE (occurred_at);

CREATE TABLE usage_events_2026_11 PARTITION OF usage_events
  FOR VALUES FROM ('2026-11-01 00:00:00+00') TO ('2026-12-01 00:00:00+00');
CREATE TABLE usage_events_2026_12 PARTITION OF usage_events
  FOR VALUES FROM ('2026-12-01 00:00:00+00') TO ('2027-01-01 00:00:00+00');
CREATE TABLE usage_events_2027_01 PARTITION OF usage_events
  FOR VALUES FROM ('2027-01-01 00:00:00+00') TO ('2027-02-01 00:00:00+00');
CREATE TABLE usage_events_2027_02 PARTITION OF usage_events
  FOR VALUES FROM ('2027-02-01 00:00:00+00') TO ('2027-03-01 00:00:00+00');

ALTER TABLE usage_events ENABLE ROW LEVEL SECURITY;
ALTER TABLE usage_events FORCE ROW LEVEL SECURITY;
CREATE POLICY usage_events_isolation ON usage_events
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE credit_grants (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  bucket_kind TEXT NOT NULL CHECK (bucket_kind IN ('included', 'pooled', 'topup')),
  initial_credits BIGINT NOT NULL CHECK (initial_credits >= 0),
  remaining_credits BIGINT NOT NULL CHECK (remaining_credits >= 0),
  expires_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

ALTER TABLE credit_grants ENABLE ROW LEVEL SECURITY;
ALTER TABLE credit_grants FORCE ROW LEVEL SECURITY;
CREATE POLICY credit_grants_isolation ON credit_grants
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE credit_reservations (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  run_id UUID NOT NULL,
  idempotency_key TEXT NOT NULL,
  reserved_credits BIGINT NOT NULL CHECK (reserved_credits >= 0),
  settled_credits BIGINT,
  status TEXT NOT NULL CHECK (status IN ('reserved', 'dispatched', 'settled', 'unknown_reconciling', 'released')),
  lease_until TIMESTAMPTZ NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, idempotency_key)
) WITH (fillfactor = 80, autovacuum_vacuum_scale_factor = 0.02, autovacuum_analyze_scale_factor = 0.01);

ALTER TABLE credit_reservations ENABLE ROW LEVEL SECURITY;
ALTER TABLE credit_reservations FORCE ROW LEVEL SECURITY;
CREATE POLICY credit_reservations_isolation ON credit_reservations
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- Unpartitioned idempotency_keys & payment_orders so global UNIQUE constraints hold across month boundaries
CREATE TABLE idempotency_keys (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  idempotency_key TEXT NOT NULL,
  request_sha256 BYTEA NOT NULL,
  response_status INTEGER NOT NULL,
  response_body JSONB NOT NULL,
  expires_at TIMESTAMPTZ NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, idempotency_key)
);

ALTER TABLE idempotency_keys ENABLE ROW LEVEL SECURITY;
ALTER TABLE idempotency_keys FORCE ROW LEVEL SECURITY;
CREATE POLICY idempotency_keys_isolation ON idempotency_keys
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE payment_orders (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  provider TEXT NOT NULL DEFAULT 'midtrans',
  external_order_id TEXT NOT NULL UNIQUE,
  amount_idr BIGINT NOT NULL CHECK (amount_idr > 0),
  credits_granted BIGINT NOT NULL CHECK (credits_granted >= 0),
  status TEXT NOT NULL CHECK (status IN ('pending', 'settled', 'refunded', 'expired', 'failed')),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE payment_events (
  id UUID PRIMARY KEY,
  order_id UUID NOT NULL REFERENCES payment_orders(id),
  status TEXT NOT NULL,
  payload_sha256 BYTEA NOT NULL,
  received_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  UNIQUE (order_id, status)
);

-- =============================================================================
-- 6. ISO 27701 / 42001 Compliance, Mobile Push Devices & Fair SKIP LOCKED Jobs
-- =============================================================================
CREATE TABLE consent_records (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  actor_user_id UUID NOT NULL REFERENCES users(id),
  scope TEXT NOT NULL,
  policy_version TEXT NOT NULL,
  accepted BOOLEAN NOT NULL,
  recorded_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

CREATE TRIGGER trg_consent_records_immutable
  BEFORE UPDATE OR DELETE ON consent_records
  FOR EACH ROW EXECUTE FUNCTION forbid_append_only_mutation();

ALTER TABLE consent_records ENABLE ROW LEVEL SECURITY;
ALTER TABLE consent_records FORCE ROW LEVEL SECURITY;
CREATE POLICY consent_records_isolation ON consent_records
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE ai_incidents (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  reporter_user_id UUID NOT NULL REFERENCES users(id),
  run_id UUID,
  category TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'investigating', 'resolved', 'dismissed')),
  resolution_note TEXT,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

ALTER TABLE ai_incidents ENABLE ROW LEVEL SECURITY;
ALTER TABLE ai_incidents FORCE ROW LEVEL SECURITY;
CREATE POLICY ai_incidents_isolation ON ai_incidents
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE tenant_retention_policies (
  tenant_id UUID PRIMARY KEY REFERENCES tenants(id),
  retention_days INTEGER NOT NULL DEFAULT 365 CHECK (retention_days >= 1),
  legal_hold BOOLEAN NOT NULL DEFAULT false,
  erasure_state TEXT NOT NULL DEFAULT 'active' CHECK (erasure_state IN ('active', 'requested', 'grace', 'purging', 'purged')),
  erasure_requested_at TIMESTAMPTZ,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE tenant_retention_policies ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_retention_policies FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_retention_policies_isolation ON tenant_retention_policies
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE push_devices (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  user_id UUID NOT NULL REFERENCES users(id),
  user_session_id UUID NOT NULL,
  platform TEXT NOT NULL CHECK (platform IN ('apns', 'fcm')),
  device_token TEXT NOT NULL,
  is_active BOOLEAN NOT NULL DEFAULT true,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_push_devices_session
    FOREIGN KEY (tenant_id, user_session_id) REFERENCES user_sessions(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE push_devices ENABLE ROW LEVEL SECURITY;
ALTER TABLE push_devices FORCE ROW LEVEL SECURITY;
CREATE POLICY push_devices_isolation ON push_devices
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- Background jobs table (no RLS; worker opens fresh TenantTx and re-authorizes per job)
CREATE TABLE jobs (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  principal_id UUID NOT NULL,
  kind TEXT NOT NULL,
  payload JSONB NOT NULL,
  status TEXT NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'running', 'succeeded', 'failed')),
  attempts INTEGER NOT NULL DEFAULT 0,
  run_after TIMESTAMPTZ NOT NULL DEFAULT now(),
  lease_until TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
) WITH (fillfactor = 80, autovacuum_vacuum_scale_factor = 0.02, autovacuum_analyze_scale_factor = 0.01);

CREATE INDEX idx_jobs_dequeue ON jobs (status, run_after, tenant_id, id) WHERE status = 'queued';

-- Least-privilege grants (parent partitioned table ONLY for usage_events, never partitions directly)
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE
  agents,
  agent_api_keys,
  mcp_servers,
  mcp_tools,
  mcp_connections,
  knowledge_base_refs,
  design_systems,
  prisms,
  prism_versions,
  credit_grants,
  credit_reservations,
  idempotency_keys,
  ai_incidents,
  tenant_retention_policies,
  push_devices
TO rantai_app;
GRANT SELECT, INSERT ON TABLE usage_events, consent_records TO rantai_app;
GRANT SELECT ON TABLE model_pricing_rates, fx_rates TO rantai_app;
GRANT SELECT, INSERT, UPDATE ON TABLE jobs TO rantai_app, rantai_maintenance;
GRANT SELECT, INSERT, UPDATE ON TABLE payment_orders, payment_events TO rantai_maintenance;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_public_links, usage_events TO rantai_maintenance;
