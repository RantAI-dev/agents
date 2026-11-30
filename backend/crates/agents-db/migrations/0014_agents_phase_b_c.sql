-- RantAI Agents v2 — Agents Phase B & Phase C:
-- 1. Persist full MCP tool `input_schema` alongside `schema_sha256` for real LLM tool schemas & drift pinning.
-- 2. Add versioned `pipeline_ids` bindings to `agents` and `agent_versions`.
-- 3. Add tenant-scoped `agent_eval_cases` and `agent_eval_runs` (FORCE RLS) for revision-keyed Publish Gates.
-- 4. Add privacy-preserving `agent_tool_events` (FORCE RLS, zero prompt/arg text) for per-version analytics.

ALTER TABLE mcp_tools
  ADD COLUMN IF NOT EXISTS input_schema JSONB NOT NULL DEFAULT '{}'::jsonb;

ALTER TABLE agents
  ADD COLUMN IF NOT EXISTS pipeline_ids UUID[] NOT NULL DEFAULT '{}';

ALTER TABLE agent_versions
  ADD COLUMN IF NOT EXISTS pipeline_ids UUID[] NOT NULL DEFAULT '{}';

CREATE TABLE IF NOT EXISTS agent_eval_cases (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  agent_id UUID NOT NULL,
  name TEXT NOT NULL,
  prompt TEXT NOT NULL,
  expected_contains JSONB NOT NULL DEFAULT '[]'::jsonb,
  forbidden_contains JSONB NOT NULL DEFAULT '[]'::jsonb,
  expected_tools JSONB NOT NULL DEFAULT '[]'::jsonb,
  created_by UUID NOT NULL REFERENCES users(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_agent_eval_cases_agent
    FOREIGN KEY (tenant_id, agent_id) REFERENCES agents(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_agent_eval_cases_agent
  ON agent_eval_cases (tenant_id, agent_id, id DESC);

ALTER TABLE agent_eval_cases ENABLE ROW LEVEL SECURITY;
ALTER TABLE agent_eval_cases FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS agent_eval_cases_isolation ON agent_eval_cases;
CREATE POLICY agent_eval_cases_isolation ON agent_eval_cases
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE IF NOT EXISTS agent_eval_runs (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  agent_id UUID NOT NULL,
  draft_revision INTEGER NOT NULL CHECK (draft_revision >= 1),
  agent_version_id UUID,
  status TEXT NOT NULL CHECK (status IN ('running', 'passed', 'failed')),
  total_cases INTEGER NOT NULL DEFAULT 0 CHECK (total_cases >= 0),
  passed_cases INTEGER NOT NULL DEFAULT 0 CHECK (passed_cases >= 0),
  results_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  run_by UUID NOT NULL REFERENCES users(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_agent_eval_runs_agent
    FOREIGN KEY (tenant_id, agent_id) REFERENCES agents(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_agent_eval_runs_agent_rev
  ON agent_eval_runs (tenant_id, agent_id, draft_revision DESC, created_at DESC);

ALTER TABLE agent_eval_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE agent_eval_runs FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS agent_eval_runs_isolation ON agent_eval_runs;
CREATE POLICY agent_eval_runs_isolation ON agent_eval_runs
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE IF NOT EXISTS agent_tool_events (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  agent_id UUID,
  agent_version_id UUID,
  run_id UUID NOT NULL,
  tool_kind TEXT NOT NULL CHECK (tool_kind IN ('kb', 'mcp', 'pipeline')),
  tool_name TEXT NOT NULL,
  ok BOOLEAN NOT NULL,
  approval_required BOOLEAN NOT NULL DEFAULT false,
  elapsed_ms BIGINT NOT NULL DEFAULT 0 CHECK (elapsed_ms >= 0),
  occurred_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

CREATE INDEX IF NOT EXISTS idx_agent_tool_events_agent
  ON agent_tool_events (tenant_id, agent_id, occurred_at DESC);

ALTER TABLE agent_tool_events ENABLE ROW LEVEL SECURITY;
ALTER TABLE agent_tool_events FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS agent_tool_events_isolation ON agent_tool_events;
CREATE POLICY agent_tool_events_isolation ON agent_tool_events
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE agent_eval_cases TO rantai_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE agent_eval_runs TO rantai_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE agent_tool_events TO rantai_app;
