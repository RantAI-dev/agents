-- A plain SET NULL on a (tenant_id, x) key also nulls tenant_id, which is NOT NULL, so deleting
-- the referenced row failed: a design system a Prism had used could never be removed.

ALTER TABLE prisms
  DROP CONSTRAINT fk_prisms_design_system,
  ADD CONSTRAINT fk_prisms_design_system FOREIGN KEY (tenant_id, design_system_id)
    REFERENCES design_systems(tenant_id, id) ON DELETE SET NULL (design_system_id);

ALTER TABLE chat_sessions
  DROP CONSTRAINT fk_chat_sessions_agent,
  ADD CONSTRAINT fk_chat_sessions_agent FOREIGN KEY (tenant_id, agent_id)
    REFERENCES agents(tenant_id, id) ON DELETE SET NULL (agent_id);

ALTER TABLE agents
  DROP CONSTRAINT fk_agents_published_version,
  ADD CONSTRAINT fk_agents_published_version FOREIGN KEY (tenant_id, published_version_id)
    REFERENCES agent_versions(tenant_id, id) ON DELETE SET NULL (published_version_id);

ALTER TABLE memory_entries
  DROP CONSTRAINT fk_memory_entries_source_chat,
  ADD CONSTRAINT fk_memory_entries_source_chat FOREIGN KEY (tenant_id, source_chat_id)
    REFERENCES chat_sessions(tenant_id, id) ON DELETE SET NULL (source_chat_id);
