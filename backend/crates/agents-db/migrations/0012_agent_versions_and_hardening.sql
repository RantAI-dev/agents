-- RantAI Agents v2 — Phase A: Immutable Agent Versions, Draft/Published Separation,
-- Optimistic Draft Locking, Run/Usage Version Attribution, and Default Agent Grant Hardening.
-- Every tenant table enforces FORCE ROW LEVEL SECURITY (USING + WITH CHECK) and composite FKs.

CREATE TABLE IF NOT EXISTS agent_versions (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  agent_id UUID NOT NULL,
  version INTEGER NOT NULL CHECK (version >= 1),
  published_by UUID NOT NULL REFERENCES users(id),
  change_summary TEXT NOT NULL DEFAULT '',
  name TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  intended_purpose TEXT NOT NULL DEFAULT '',
  risk_tier TEXT NOT NULL DEFAULT 'low' CHECK (risk_tier IN ('low', 'medium', 'high')),
  system_prompt TEXT NOT NULL DEFAULT '',
  model_id TEXT NOT NULL DEFAULT 'auto',
  opening_questions JSONB NOT NULL DEFAULT '[]'::jsonb,
  cite_sources BOOLEAN NOT NULL DEFAULT true,
  only_from_sources BOOLEAN NOT NULL DEFAULT false,
  memory_enabled BOOLEAN NOT NULL DEFAULT true,
  answer_length TEXT NOT NULL DEFAULT 'balanced'
    CHECK (answer_length IN ('short', 'balanced', 'thorough')),
  refused_topics TEXT NOT NULL DEFAULT '',
  kb_ids UUID[] NOT NULL DEFAULT '{}',
  tool_ids UUID[] NOT NULL DEFAULT '{}',
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, agent_id, version),
  CONSTRAINT fk_agent_versions_agent
    FOREIGN KEY (tenant_id, agent_id)
    REFERENCES agents(tenant_id, id)
    ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_agent_versions_agent
  ON agent_versions (tenant_id, agent_id, version DESC);

ALTER TABLE agent_versions ENABLE ROW LEVEL SECURITY;
ALTER TABLE agent_versions FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS agent_versions_isolation ON agent_versions;
CREATE POLICY agent_versions_isolation ON agent_versions
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

ALTER TABLE agents
  ADD COLUMN IF NOT EXISTS published_version_id UUID,
  ADD COLUMN IF NOT EXISTS draft_revision INTEGER NOT NULL DEFAULT 1,
  ADD COLUMN IF NOT EXISTS has_unpublished_changes BOOLEAN NOT NULL DEFAULT false;

DO $$
BEGIN
  IF NOT EXISTS (
    SELECT 1 FROM pg_constraint WHERE conname = 'fk_agents_published_version'
  ) THEN
    ALTER TABLE agents
      ADD CONSTRAINT fk_agents_published_version
      FOREIGN KEY (tenant_id, published_version_id)
      REFERENCES agent_versions(tenant_id, id)
      ON DELETE SET NULL;
  END IF;
END $$;

-- Backfill immutable vN snapshots and tighten default-agent grants per tenant under FORCE RLS.
DO $$
DECLARE
  t RECORD;
BEGIN
  FOR t IN SELECT id FROM tenants LOOP
    PERFORM set_config('app.tenant_id', t.id::text, true);

    WITH inserted AS (
      INSERT INTO agent_versions (
        id, tenant_id, agent_id, version, published_by, change_summary,
        name, description, intended_purpose, risk_tier, system_prompt, model_id,
        opening_questions, cite_sources, only_from_sources, memory_enabled,
        answer_length, refused_topics, kb_ids, tool_ids, created_at
      )
      SELECT
        gen_random_uuid(),
        a.tenant_id, a.id, a.version, a.owner_user_id, 'Initial published version',
        a.name, a.description, a.intended_purpose, a.risk_tier, a.system_prompt, a.model_id,
        a.opening_questions, a.cite_sources, a.only_from_sources, a.memory_enabled,
        a.answer_length, a.refused_topics, a.kb_ids, a.tool_ids, a.updated_at
      FROM agents a
      WHERE a.status = 'published'
        AND a.published_version_id IS NULL
        AND a.deleted_at IS NULL
      ON CONFLICT (tenant_id, agent_id, version) DO NOTHING
      RETURNING id, tenant_id, agent_id
    )
    UPDATE agents a
    SET published_version_id = i.id,
        has_unpublished_changes = false
    FROM inserted i
    WHERE a.tenant_id = i.tenant_id
      AND a.id = i.agent_id
      AND a.published_version_id IS NULL;

    UPDATE resource_grants g
    SET access_level = 'view'
    FROM agents a
    WHERE g.tenant_id = a.tenant_id
      AND g.resource_kind = 'agent'
      AND g.resource_id = a.id
      AND g.principal_kind = 'tenant'
      AND g.access_level = 'edit'
      AND a.intended_purpose IN ('default:just-chat', 'default:knowledge-chat');

    INSERT INTO resource_grants (
      id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level
    )
    SELECT
      gen_random_uuid(),
      a.tenant_id,
      'agent',
      a.id,
      'user',
      tm.user_id,
      'admin'
    FROM agents a
    JOIN tenant_memberships tm
      ON tm.tenant_id = a.tenant_id AND tm.role_slug = 'admin' AND tm.status = 'active'
    WHERE a.intended_purpose IN ('default:just-chat', 'default:knowledge-chat')
      AND a.deleted_at IS NULL
    ON CONFLICT (tenant_id, resource_kind, resource_id, principal_kind, principal_id)
    DO UPDATE SET access_level = 'admin';
  END LOOP;
  PERFORM set_config('app.tenant_id', '', true);
END $$;

-- Attribute chat runs and usage events to the exact agent + immutable version that ran.
ALTER TABLE chat_runs
  ADD COLUMN IF NOT EXISTS agent_id UUID,
  ADD COLUMN IF NOT EXISTS agent_version_id UUID;

ALTER TABLE usage_events
  ADD COLUMN IF NOT EXISTS agent_id UUID,
  ADD COLUMN IF NOT EXISTS agent_version_id UUID;

CREATE INDEX IF NOT EXISTS idx_usage_events_agent
  ON usage_events (tenant_id, agent_id, occurred_at DESC)
  WHERE agent_id IS NOT NULL;

GRANT SELECT, INSERT, UPDATE, DELETE ON agent_versions TO rantai_app;
