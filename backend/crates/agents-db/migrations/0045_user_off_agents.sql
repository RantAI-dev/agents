-- Agents a person turned off for themselves: their picker leaves them out and Auto skips them.
-- A row only narrows what that one person is offered. It never changes who may use an agent.

CREATE TABLE IF NOT EXISTS user_off_agents (
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  user_id UUID NOT NULL,
  agent_id UUID NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, user_id, agent_id),
  CONSTRAINT fk_user_off_agents_membership
    FOREIGN KEY (tenant_id, user_id)
    REFERENCES tenant_memberships(tenant_id, user_id) ON DELETE CASCADE,
  CONSTRAINT fk_user_off_agents_agent
    FOREIGN KEY (tenant_id, agent_id) REFERENCES agents(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE user_off_agents ENABLE ROW LEVEL SECURITY;
ALTER TABLE user_off_agents FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS user_off_agents_isolation ON user_off_agents;
CREATE POLICY user_off_agents_isolation ON user_off_agents
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
GRANT SELECT, INSERT, DELETE ON TABLE user_off_agents TO rantai_app;
