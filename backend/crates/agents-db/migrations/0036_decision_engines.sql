-- Two decision backends, and the comparison between them
-- (`docs/design/decision-engine.md` §5.1).
--
-- A turn's route and topic verdict can come from either the language-model decision call or a
-- decision model (a Decisions-API model such as TypeSafe Jev). Both produce the same decision, so
-- the audit log needs to say which one answered, and — when the tenant compares them — what the
-- other one would have said.
--
-- All five columns are additive with defaults, so a rolling deploy keeps writing valid rows: a
-- pre-0036 pod inserts without naming them and gets `engine = 'llm'`, which is what every existing
-- row came from.
--
-- `engine` is NOT NULL because every decision row has one: the backend the route came from. A turn
-- that called no backend (a fixed chat with no topic layer, or a safety-model-only row) records the
-- tenant's configured engine, because a NULL is not accepted and naming a backend that produced
-- nothing would be worse.
--
-- `agreed` is NULL when there is no comparison to make (compare off, the other engine produced no
-- answer, or this turn fell back after the tenant's engine failed). NULL and FALSE are different
-- records: "nobody compared" is not "the two disagreed".

ALTER TABLE decision_events
  ADD COLUMN IF NOT EXISTS engine TEXT NOT NULL DEFAULT 'llm'
    CHECK (engine IN ('llm', 'decision_model')),
  ADD COLUMN IF NOT EXISTS shadow_engine TEXT NULL
    CHECK (shadow_engine IS NULL OR shadow_engine IN ('llm', 'decision_model')),
  -- The agent the other engine would have routed to. Deliberately not a foreign key: `agent_ids`
  -- above is a plain UUID[] for the same reason, and a hard-deleted agent must not take a decision
  -- record with it.
  ADD COLUMN IF NOT EXISTS shadow_agent_id UUID NULL,
  ADD COLUMN IF NOT EXISTS shadow_latency_ms INT NULL,
  ADD COLUMN IF NOT EXISTS agreed BOOLEAN NULL;

-- The admin routing view reads a tenant's decisions by engine to answer "how often do the two
-- disagree", which is the question `routing.compare` exists for.
CREATE INDEX IF NOT EXISTS idx_decision_events_engine
  ON decision_events (tenant_id, engine, created_at DESC);

COMMENT ON COLUMN decision_events.engine IS
  'Backend that produced the route: llm or decision_model (§5.1).';
COMMENT ON COLUMN decision_events.shadow_engine IS
  'Backend run beside the primary by routing.compare; NULL when compare was off.';
COMMENT ON COLUMN decision_events.agreed IS
  'Whether both backends named the same agent; NULL when no comparison was made.';

-- No policy or RLS change: the row-level policy on decision_events already covers these columns,
-- and the append-only grant (SELECT, INSERT) is unchanged, so a decision row still cannot be
-- rewritten after the fact.
