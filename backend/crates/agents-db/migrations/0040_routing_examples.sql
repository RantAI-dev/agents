-- Workspace routing examples and routing previews (`docs/design/routing-examples.md`).
-- All additive; the new table is tenant-scoped with forced RLS, same grants style as 0039.

-- ---------------------------------------------------------------------------
-- routing_examples — examples kept apart from the agent's published version
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS routing_examples (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  agent_id UUID NOT NULL,
  text TEXT NOT NULL,
  created_by UUID REFERENCES users(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_routing_examples_agent
    FOREIGN KEY (tenant_id, agent_id)
    REFERENCES agents(tenant_id, id)
    ON DELETE CASCADE
);

-- A duplicate example (case-insensitive, after trimming) is rejected per agent.
CREATE UNIQUE INDEX IF NOT EXISTS uq_routing_examples_agent_text
  ON routing_examples (tenant_id, agent_id, (lower(btrim(text))));

CREATE INDEX IF NOT EXISTS idx_routing_examples_agent_created
  ON routing_examples (tenant_id, agent_id, created_at ASC, id ASC);

ALTER TABLE routing_examples ENABLE ROW LEVEL SECURITY;
ALTER TABLE routing_examples FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS routing_examples_isolation ON routing_examples;
CREATE POLICY routing_examples_isolation ON routing_examples
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- No UPDATE grant: an edit is a delete and an add.
GRANT SELECT, INSERT, DELETE ON TABLE routing_examples TO rantai_app;

-- ---------------------------------------------------------------------------
-- routing_test_runs gains the preview proposal columns
-- ---------------------------------------------------------------------------

ALTER TABLE routing_test_runs
  ADD COLUMN IF NOT EXISTS proposal_agent_id UUID NULL,
  ADD COLUMN IF NOT EXISTS proposal_text TEXT NULL,
  ADD COLUMN IF NOT EXISTS source_case_id UUID NULL,
  ADD COLUMN IF NOT EXISTS preview JSONB NULL;

ALTER TABLE routing_test_runs
  DROP CONSTRAINT IF EXISTS fk_routing_test_runs_proposal_agent;
ALTER TABLE routing_test_runs
  ADD CONSTRAINT fk_routing_test_runs_proposal_agent
    FOREIGN KEY (tenant_id, proposal_agent_id)
    REFERENCES agents(tenant_id, id)
    ON DELETE CASCADE;

ALTER TABLE routing_test_runs
  DROP CONSTRAINT IF EXISTS fk_routing_test_runs_source_case;
ALTER TABLE routing_test_runs
  ADD CONSTRAINT fk_routing_test_runs_source_case
    FOREIGN KEY (tenant_id, source_case_id)
    REFERENCES routing_test_cases(tenant_id, id)
    ON DELETE SET NULL (source_case_id);

ALTER TABLE routing_test_runs
  DROP CONSTRAINT IF EXISTS ck_routing_test_runs_proposal_pair;
ALTER TABLE routing_test_runs
  ADD CONSTRAINT ck_routing_test_runs_proposal_pair
    CHECK ((proposal_agent_id IS NULL) = (proposal_text IS NULL));
