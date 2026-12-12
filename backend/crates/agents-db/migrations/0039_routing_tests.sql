-- Routing tests and recorded routing corrections (`docs/design/routing-tests.md` F3 and the
-- saved-tests data model). All additive; every table is tenant-scoped with forced RLS.

-- ---------------------------------------------------------------------------
-- routing_feedback — one row per recorded switch away from a routed reply (F3)
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS routing_feedback (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  decision_id UUID NOT NULL,
  session_id UUID NOT NULL,
  from_agent_id UUID NOT NULL,
  to_agent_id UUID NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT uq_routing_feedback_decision UNIQUE (tenant_id, decision_id),
  CONSTRAINT fk_routing_feedback_session
    FOREIGN KEY (tenant_id, session_id)
    REFERENCES chat_sessions(tenant_id, id)
    ON DELETE CASCADE,
  CONSTRAINT fk_routing_feedback_decision
    FOREIGN KEY (tenant_id, decision_id)
    REFERENCES decision_events(tenant_id, id)
    ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_routing_feedback_session
  ON routing_feedback (tenant_id, session_id, created_at DESC);

ALTER TABLE routing_feedback ENABLE ROW LEVEL SECURITY;
ALTER TABLE routing_feedback FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS routing_feedback_isolation ON routing_feedback;
CREATE POLICY routing_feedback_isolation ON routing_feedback
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- Written once by the pin transaction, read later by correction suggestions, and removed only by
-- the session cascade: no UPDATE grant.
GRANT SELECT, INSERT, DELETE ON TABLE routing_feedback TO rantai_app;

-- ---------------------------------------------------------------------------
-- routing_test_cases — saved messages with their expected agent
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS routing_test_cases (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  message TEXT NOT NULL,
  expected_kind TEXT NOT NULL CHECK (expected_kind IN ('agent', 'default')),
  expected_agent_id UUID NULL,
  created_by UUID REFERENCES users(id),
  updated_by UUID REFERENCES users(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_routing_test_cases_expected_agent
    FOREIGN KEY (tenant_id, expected_agent_id)
    REFERENCES agents(tenant_id, id)
    ON DELETE SET NULL (expected_agent_id)
);

-- A duplicate message (case-insensitive, after trimming) is rejected per tenant.
CREATE UNIQUE INDEX IF NOT EXISTS uq_routing_test_cases_message
  ON routing_test_cases (tenant_id, (lower(btrim(message))));

CREATE INDEX IF NOT EXISTS idx_routing_test_cases_created
  ON routing_test_cases (tenant_id, created_at, id);

ALTER TABLE routing_test_cases ENABLE ROW LEVEL SECURITY;
ALTER TABLE routing_test_cases FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS routing_test_cases_isolation ON routing_test_cases;
CREATE POLICY routing_test_cases_isolation ON routing_test_cases
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE routing_test_cases TO rantai_app;

-- ---------------------------------------------------------------------------
-- routing_test_runs — one queued execution of the whole case set
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS routing_test_runs (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  status TEXT NOT NULL CHECK (status IN ('queued', 'running', 'passed', 'failed', 'error', 'cancelled')),
  engine TEXT NULL CHECK (engine IS NULL OR engine IN ('llm', 'decision_model')),
  policy_version INT NOT NULL,
  suite_sha256 TEXT NULL,
  total_cases INT NOT NULL DEFAULT 0 CHECK (total_cases >= 0),
  completed_cases INT NOT NULL DEFAULT 0 CHECK (completed_cases >= 0),
  passed_cases INT NOT NULL DEFAULT 0 CHECK (passed_cases >= 0),
  unavailable_cases INT NOT NULL DEFAULT 0 CHECK (unavailable_cases >= 0),
  pass_rate REAL NULL,
  -- Case ids, agent ids and numbers only: no message text and no names ever land here.
  results JSONB NOT NULL DEFAULT '[]'::jsonb,
  error_code TEXT NULL,
  job_id UUID NULL,
  heartbeat_at TIMESTAMPTZ NULL,
  started_at TIMESTAMPTZ NULL,
  finished_at TIMESTAMPTZ NULL,
  created_by UUID REFERENCES users(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

CREATE UNIQUE INDEX IF NOT EXISTS routing_test_runs_one_active
  ON routing_test_runs (tenant_id) WHERE status IN ('queued', 'running');

CREATE INDEX IF NOT EXISTS idx_routing_test_runs_recent
  ON routing_test_runs (tenant_id, created_at DESC, id DESC);

ALTER TABLE routing_test_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE routing_test_runs FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS routing_test_runs_isolation ON routing_test_runs;
CREATE POLICY routing_test_runs_isolation ON routing_test_runs
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE routing_test_runs TO rantai_app;
