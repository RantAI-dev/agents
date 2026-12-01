-- RantAI Agents v2 — Pipeline Wave 3: immutable versions, durable step attempts, resumable runs.
--
-- 1. `pipeline_versions` freezes the exact step list a run was started from, so a later
--    `PATCH /v1/pipelines/{id}` (v2) can never mutate a run that is still in flight on v1.
-- 2. `pipeline_runs` gains the pinned version, an idempotency key, the caller's input and KB
--    scope, the authorization epoch the run was authorized against, and a bounded error summary.
-- 3. `pipeline_run_steps` records one durable row per step with its attempt count and the
--    `mcp_invocations` id that a paused step is waiting on. This is the source of truth;
--    `pipeline_runs.step_states_json` stays as a derived snapshot for existing readers.

-- =============================================================================
-- 1. Immutable pipeline versions
-- =============================================================================
CREATE TABLE pipeline_versions (
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  pipeline_id UUID NOT NULL,
  version INTEGER NOT NULL,
  steps_json JSONB NOT NULL,
  created_by UUID REFERENCES users(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, pipeline_id, version),
  CONSTRAINT fk_pipeline_versions_pipeline
    FOREIGN KEY (tenant_id, pipeline_id) REFERENCES pipelines(tenant_id, id) ON DELETE CASCADE
);

-- `pipelines` is a FORCE-RLS table, so the migration role is subject to its policy too. The
-- backfill must therefore run with RLS temporarily off or it silently matches zero rows; restore
-- ENABLE + FORCE immediately afterwards (same pattern as 0024_mcp_invocations_and_catalog.sql).
ALTER TABLE pipelines DISABLE ROW LEVEL SECURITY;
INSERT INTO pipeline_versions (tenant_id, pipeline_id, version, steps_json, created_by)
SELECT p.tenant_id, p.id, p.version, p.steps_json, p.owner_user_id
FROM pipelines p
ON CONFLICT (tenant_id, pipeline_id, version) DO NOTHING;
ALTER TABLE pipelines ENABLE ROW LEVEL SECURITY;
ALTER TABLE pipelines FORCE ROW LEVEL SECURITY;

ALTER TABLE pipeline_versions ENABLE ROW LEVEL SECURITY;
ALTER TABLE pipeline_versions FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS pipeline_versions_isolation ON pipeline_versions;
CREATE POLICY pipeline_versions_isolation ON pipeline_versions
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE pipeline_versions TO rantai_app;

-- =============================================================================
-- 2. Durable, resumable pipeline runs
-- =============================================================================
ALTER TABLE pipeline_runs
  ADD COLUMN IF NOT EXISTS pipeline_version INTEGER NOT NULL DEFAULT 1,
  ADD COLUMN IF NOT EXISTS idempotency_key TEXT,
  ADD COLUMN IF NOT EXISTS input_json JSONB,
  ADD COLUMN IF NOT EXISTS kb_scope_ids UUID[],
  ADD COLUMN IF NOT EXISTS authz_epoch INTEGER NOT NULL DEFAULT 1,
  ADD COLUMN IF NOT EXISTS error_summary TEXT;

-- The status domain grows `outcome_unknown` (a remote call whose result we never observed).
-- The original CHECK was created inline, so its name is generated; drop every CHECK on
-- `pipeline_runs` that mentions `status` and install one explicitly named constraint.
DO $$
DECLARE
  existing RECORD;
BEGIN
  FOR existing IN
    SELECT con.conname
    FROM pg_constraint con
    JOIN pg_class rel ON rel.oid = con.conrelid
    JOIN pg_namespace ns ON ns.oid = rel.relnamespace
    WHERE rel.relname = 'pipeline_runs'
      AND ns.nspname = current_schema()
      AND con.contype = 'c'
      AND pg_get_constraintdef(con.oid) ILIKE '%status%'
  LOOP
    EXECUTE format('ALTER TABLE pipeline_runs DROP CONSTRAINT %I', existing.conname);
  END LOOP;
END
$$;

ALTER TABLE pipeline_runs
  ADD CONSTRAINT chk_pipeline_runs_status
  CHECK (status IN (
    'pending', 'awaiting_approval', 'running', 'succeeded', 'failed', 'cancelled',
    'outcome_unknown'
  ));

-- One start request per (tenant, pipeline, actor, key). Partial, so the overwhelmingly common
-- NULL key never collides with another run.
CREATE UNIQUE INDEX IF NOT EXISTS uq_pipeline_runs_idempotency
  ON pipeline_runs (tenant_id, pipeline_id, actor_user_id, idempotency_key)
  WHERE idempotency_key IS NOT NULL;

-- =============================================================================
-- 3. Per-step durable attempts
-- =============================================================================
CREATE TABLE pipeline_run_steps (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  run_id UUID NOT NULL,
  step_index INTEGER NOT NULL,
  step_name TEXT NOT NULL,
  tool_name TEXT NOT NULL,
  -- Pinned MCP target; NULL for `echo` / `kb_search` steps.
  server_id UUID,
  tool_id UUID,
  status TEXT NOT NULL
    CHECK (status IN (
      'pending', 'awaiting_approval', 'running', 'succeeded', 'failed', 'outcome_unknown',
      'cancelled'
    )),
  -- Incremented by the atomic claim, so a concurrent resume can be told apart from a retry.
  attempt INTEGER NOT NULL DEFAULT 0,
  -- The `mcp_invocations` row this step is paused on, if any.
  invocation_id UUID,
  output_json JSONB,
  error_summary TEXT,
  started_at TIMESTAMPTZ,
  finished_at TIMESTAMPTZ,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, run_id, step_index),
  CONSTRAINT fk_pipeline_run_steps_run
    FOREIGN KEY (tenant_id, run_id) REFERENCES pipeline_runs(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE pipeline_run_steps ENABLE ROW LEVEL SECURITY;
ALTER TABLE pipeline_run_steps FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS pipeline_run_steps_isolation ON pipeline_run_steps;
CREATE POLICY pipeline_run_steps_isolation ON pipeline_run_steps
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE pipeline_run_steps TO rantai_app;
