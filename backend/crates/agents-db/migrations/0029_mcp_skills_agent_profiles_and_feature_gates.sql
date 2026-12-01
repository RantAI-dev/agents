-- RantAI Agents v2 — MCP smart classification, per-user activation, agent MCP profiles, and
-- workspace feature gates.
--
-- One migration because the columns and tables below are read by the release that writes them:
-- 1. `mcp_servers` gains the built-in `skill_md` (LLM usage guidance for one integration) and the
--    `is_global` flag that marks a workspace-level integration (built-in catalog apps and
--    `tenant_service` servers) whose configuration only a tenant admin may change.
-- 2. `user_mcp_preferences` is the per-user activation switch and per-user tool disable list. The
--    server itself stays workspace-configured; this row is only ever read/written for its owner.
-- 3. `agent_mcp_profiles` is the per-agent binding of one MCP server: an agent-scoped `skill_md`
--    (copied from the server on attach, then free to diverge), a HITL posture, and per-tool
--    overrides. It is the authoritative tool source for that agent/server pair.
-- 4. `tenant_feature_policies` gates the member-facing pages (Agents / Tools / Knowledge / Prisms)
--    so a workspace can be Chat-and-Creations-only. Chat execution, HITL approvals and RAG
--    retrieval deliberately stay available.
--
-- Composite foreign keys: `agents` and `mcp_servers` are keyed by `(tenant_id, id)`, so a child row
-- must reference the pair. A bare `REFERENCES agents(id)` would fail (no unique constraint on `id`
-- alone) and, worse, would let a cross-tenant child row through.

-- ---------------------------------------------------------------------------
-- 1. mcp_servers
-- ---------------------------------------------------------------------------

ALTER TABLE mcp_servers
  ADD COLUMN IF NOT EXISTS skill_md TEXT NOT NULL DEFAULT '',
  ADD COLUMN IF NOT EXISTS is_global BOOLEAN NOT NULL DEFAULT false;

-- FORCE RLS also applies to the (non-BYPASSRLS) table owner, so the backfill must drop RLS or it
-- silently matches zero rows — the same trap 0024 documents for its ownership backfill.
ALTER TABLE mcp_servers DISABLE ROW LEVEL SECURITY;
UPDATE mcp_servers
SET is_global = true
WHERE catalog_id IS NOT NULL OR credential_mode = 'tenant_service';
ALTER TABLE mcp_servers ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_servers FORCE ROW LEVEL SECURITY;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE mcp_servers TO rantai_app;

CREATE INDEX IF NOT EXISTS idx_mcp_servers_tenant_global
  ON mcp_servers (tenant_id, is_global)
  WHERE is_global;

-- ---------------------------------------------------------------------------
-- 2. user_mcp_preferences — per-user activation
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS user_mcp_preferences (
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  server_id UUID NOT NULL,
  is_enabled BOOLEAN NOT NULL DEFAULT true,
  disabled_tool_ids UUID[] NOT NULL DEFAULT '{}',
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, user_id, server_id),
  CONSTRAINT fk_user_mcp_preferences_server
    FOREIGN KEY (tenant_id, server_id) REFERENCES mcp_servers(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE user_mcp_preferences ENABLE ROW LEVEL SECURITY;
ALTER TABLE user_mcp_preferences FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS user_mcp_preferences_isolation ON user_mcp_preferences;
-- A preference is private to its owner, so the policy narrows on BOTH the tenant and the caller.
-- The setting is read through `app_user_id()` (NULLIF(current_setting('app.user_id', true), ''))
-- so a session without a user id sees zero rows instead of failing the cast.
CREATE POLICY user_mcp_preferences_isolation ON user_mcp_preferences
  USING (tenant_id = app_tenant_id() AND user_id = app_user_id())
  WITH CHECK (tenant_id = app_tenant_id() AND user_id = app_user_id());
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE user_mcp_preferences TO rantai_app;

-- ---------------------------------------------------------------------------
-- 3. agent_mcp_profiles — per-agent MCP binding
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS agent_mcp_profiles (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  agent_id UUID NOT NULL,
  server_id UUID NOT NULL,
  is_enabled BOOLEAN NOT NULL DEFAULT true,
  skill_md TEXT NOT NULL DEFAULT '',
  hitl_policy TEXT NOT NULL DEFAULT 'inherit'
    CHECK (hitl_policy IN ('inherit', 'automatic', 'ask', 'disabled')),
  tool_overrides_json JSONB NOT NULL DEFAULT '{}'::jsonb,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  UNIQUE (tenant_id, agent_id, server_id),
  CONSTRAINT fk_agent_mcp_profiles_agent
    FOREIGN KEY (tenant_id, agent_id) REFERENCES agents(tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_agent_mcp_profiles_server
    FOREIGN KEY (tenant_id, server_id) REFERENCES mcp_servers(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_agent_mcp_profiles_agent
  ON agent_mcp_profiles (tenant_id, agent_id);

ALTER TABLE agent_mcp_profiles ENABLE ROW LEVEL SECURITY;
ALTER TABLE agent_mcp_profiles FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS agent_mcp_profiles_isolation ON agent_mcp_profiles;
CREATE POLICY agent_mcp_profiles_isolation ON agent_mcp_profiles
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE agent_mcp_profiles TO rantai_app;

-- ---------------------------------------------------------------------------
-- 4. tenant_feature_policies — member page gates
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS tenant_feature_policies (
  tenant_id UUID PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
  allow_member_agents_page BOOLEAN NOT NULL DEFAULT true,
  allow_member_tools_page BOOLEAN NOT NULL DEFAULT true,
  allow_member_knowledge_page BOOLEAN NOT NULL DEFAULT true,
  allow_member_prisms_page BOOLEAN NOT NULL DEFAULT true,
  updated_by UUID,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE tenant_feature_policies ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_feature_policies FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_feature_policies_isolation ON tenant_feature_policies;
-- Missing row means "everything allowed": the application default, not a permissive policy.
CREATE POLICY tenant_feature_policies_isolation ON tenant_feature_policies
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE tenant_feature_policies TO rantai_app;
