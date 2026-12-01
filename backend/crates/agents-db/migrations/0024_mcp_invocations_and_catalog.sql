-- RantAI Agents v2 — MCP Wave 1: durable invocations, server ownership & catalog state
-- 1. `mcp_servers` gains an explicit owner, a monotonic `security_revision`, and sync status.
-- 2. `mcp_tools` splits the *approved* pin from the *observed* schema so drift can be detected
--    without ever silently re-pinning what a user approved.
-- 3. `mcp_invocations` records every approval-gated call durably (chat, pipeline, agent test,
--    playground) with actor + tenant isolation under FORCE RLS.

ALTER TABLE mcp_servers
  ADD COLUMN IF NOT EXISTS owner_user_id UUID REFERENCES users(id),
  ADD COLUMN IF NOT EXISTS security_revision BIGINT NOT NULL DEFAULT 1,
  ADD COLUMN IF NOT EXISTS catalog_generation BIGINT NOT NULL DEFAULT 0,
  ADD COLUMN IF NOT EXISTS last_sync_at TIMESTAMPTZ,
  ADD COLUMN IF NOT EXISTS last_sync_status TEXT,
  ADD COLUMN IF NOT EXISTS last_sync_error TEXT;

-- FORCE RLS applies to the (non-BYPASSRLS) table owner too, so a maintenance backfill must drop
-- RLS for the duration of the UPDATE or it silently matches zero rows in every tenant.
ALTER TABLE mcp_servers DISABLE ROW LEVEL SECURITY;
-- Backfill ownership from the creator's Admin grant written by `grant_creator`. DISTINCT ON
-- keeps the pick deterministic when a legacy server carries more than one Admin grant.
UPDATE mcp_servers s
SET owner_user_id = pick.principal_id
FROM (
  SELECT DISTINCT ON (g.tenant_id, g.resource_id)
         g.tenant_id, g.resource_id, g.principal_id
  FROM resource_grants g
  WHERE g.resource_kind = 'mcp_server'
    AND g.principal_kind = 'user'
    AND g.access_level = 'admin'
  ORDER BY g.tenant_id, g.resource_id, g.created_at ASC, g.id ASC
) pick
WHERE s.tenant_id = pick.tenant_id
  AND s.id = pick.resource_id
  AND s.owner_user_id IS NULL;
ALTER TABLE mcp_servers ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_servers FORCE ROW LEVEL SECURITY;

CREATE INDEX IF NOT EXISTS idx_mcp_servers_tenant_owner
  ON mcp_servers (tenant_id, owner_user_id)
  WHERE owner_user_id IS NOT NULL;

ALTER TABLE mcp_tools
  ADD COLUMN IF NOT EXISTS approved_schema_sha256 TEXT,
  ADD COLUMN IF NOT EXISTS observed_schema_sha256 TEXT,
  ADD COLUMN IF NOT EXISTS catalog_state TEXT NOT NULL DEFAULT 'active'
    CHECK (catalog_state IN ('active', 'drift', 'removed')),
  ADD COLUMN IF NOT EXISTS last_seen_generation BIGINT NOT NULL DEFAULT 0;

-- Same FORCE-RLS caveat as above: backfill with RLS temporarily off, then restore it.
ALTER TABLE mcp_tools DISABLE ROW LEVEL SECURITY;
-- Existing tools were pinned at creation time, so the observed schema is the approved one.
UPDATE mcp_tools
SET approved_schema_sha256 = schema_sha256
WHERE approved_schema_sha256 IS NULL;

UPDATE mcp_tools
SET observed_schema_sha256 = schema_sha256
WHERE observed_schema_sha256 IS NULL;
ALTER TABLE mcp_tools ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_tools FORCE ROW LEVEL SECURITY;

ALTER TABLE mcp_tools
  ALTER COLUMN approved_schema_sha256 SET NOT NULL,
  ALTER COLUMN observed_schema_sha256 SET NOT NULL;

CREATE INDEX IF NOT EXISTS idx_mcp_tools_catalog_state
  ON mcp_tools (tenant_id, server_id, catalog_state);

CREATE TABLE mcp_invocations (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  actor_user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  server_id UUID NOT NULL,
  tool_id UUID NOT NULL,
  tool_name TEXT NOT NULL,
  origin_kind TEXT NOT NULL
    CHECK (origin_kind IN ('chat', 'pipeline', 'agent_test', 'playground')),
  origin_call_id TEXT NOT NULL,
  security_revision BIGINT NOT NULL DEFAULT 1,
  approved_schema_sha256 TEXT NOT NULL,
  jcs_args_hash TEXT NOT NULL,
  -- Redacted, model-safe preview shown in the consent UI (never the raw effective arguments).
  args_preview_json JSONB NOT NULL DEFAULT '{}'::jsonb,
  -- AES-256-GCM sealed effective arguments so an approved call can resume without replaying an
  -- untrusted model turn. NULL when the caller did not need to persist resumable arguments.
  args_sealed_envelope JSONB,
  decision TEXT NOT NULL DEFAULT 'pending'
    CHECK (decision IN ('pending', 'approved', 'denied', 'expired')),
  execution_state TEXT NOT NULL DEFAULT 'awaiting_decision'
    CHECK (execution_state IN ('awaiting_decision', 'ready', 'running', 'completed', 'failed', 'denied')),
  result_summary TEXT,
  expires_at TIMESTAMPTZ NOT NULL,
  decided_at TIMESTAMPTZ,
  executed_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  -- A single origin event (one chat tool call, one pipeline step, one playground run) can only
  -- ever produce one invocation row, so a retried request is idempotent instead of duplicating.
  UNIQUE (tenant_id, origin_kind, origin_call_id),
  CONSTRAINT fk_mcp_invocations_server
    FOREIGN KEY (tenant_id, server_id) REFERENCES mcp_servers(tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_mcp_invocations_tool
    FOREIGN KEY (tenant_id, tool_id) REFERENCES mcp_tools(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX idx_mcp_invocations_actor_pending
  ON mcp_invocations (tenant_id, actor_user_id, created_at DESC);

ALTER TABLE mcp_invocations ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_invocations FORCE ROW LEVEL SECURITY;
CREATE POLICY mcp_invocations_isolation ON mcp_invocations
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id() AND actor_user_id = app_user_id())
  WITH CHECK (tenant_id = app_tenant_id() AND actor_user_id = app_user_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE mcp_invocations TO rantai_app;
