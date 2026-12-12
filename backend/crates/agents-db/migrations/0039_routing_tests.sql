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
