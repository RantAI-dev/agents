-- Detaching an MCP server from an agent must reach live chats at once, like every other profile
-- change. A published version is immutable and may still list that server's tools from before the
-- profile existed, so deleting the profile row handed those tools back.
--
-- This records up to which version the server is detached. A later version lists what its publisher
-- chose, so it is not affected and nothing has to clean these rows up. They live outside
-- agent_mcp_profiles so that a server still running the previous release keeps working unchanged.
-- (0042 belongs to a change developed alongside this one.)

CREATE TABLE IF NOT EXISTS agent_mcp_detachments (
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  agent_id UUID NOT NULL,
  server_id UUID NOT NULL,
  through_version INTEGER NOT NULL,
  detached_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, agent_id, server_id),
  CONSTRAINT fk_agent_mcp_detachments_agent
    FOREIGN KEY (tenant_id, agent_id) REFERENCES agents(tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_agent_mcp_detachments_server
    FOREIGN KEY (tenant_id, server_id) REFERENCES mcp_servers(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE agent_mcp_detachments ENABLE ROW LEVEL SECURITY;
ALTER TABLE agent_mcp_detachments FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS agent_mcp_detachments_isolation ON agent_mcp_detachments;
CREATE POLICY agent_mcp_detachments_isolation ON agent_mcp_detachments
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE agent_mcp_detachments TO rantai_app;
