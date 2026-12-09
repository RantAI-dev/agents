-- Decision routing and L1 topic policy for chat (`docs/design/decision-engine.md` §3, §5, §6, §7).
--
-- Five changes, all additive so a rolling deploy keeps working:
--
-- 1. An agent can be taken out of the router's pool (`routable`), and carries the example prompts
--    the router matches on (`route_examples`). The example prompts live on `agents` while they are
--    edited and are copied onto each published snapshot, so what the router sees is what was
--    published — the same rule as every other behavioural field on a version.
-- 2. A chat session is `fixed` (today's behaviour: one agent for the life of the chat) or `auto`
--    (the router picks per turn). The default is `fixed`, so every existing session keeps exactly
--    the behaviour it had.
-- 3. An assistant message records which agent answered it (`routed_agent_id`), which rule chose it
--    (`route_step`) and which decision record produced it (`decision_id`).
-- 4. `decision_events` is the audit log: tenant, session, policy version, route step, the agents
--    considered, confidence, policy action, categories, model and latency. It deliberately has no
--    column for the user's text — the decision log must never become a second copy of chat.
-- 5. The seeded Knowledge Chat agent gets bilingual example prompts so the router can find it;
--    Just Chat stays the default fallback (§6).

-- ---------------------------------------------------------------------------
-- 1. agents / agent_versions
-- ---------------------------------------------------------------------------

ALTER TABLE agents
  ADD COLUMN IF NOT EXISTS routable BOOLEAN NOT NULL DEFAULT true,
  ADD COLUMN IF NOT EXISTS route_examples TEXT[] NOT NULL DEFAULT '{}';

ALTER TABLE agent_versions
  ADD COLUMN IF NOT EXISTS route_examples TEXT[] NOT NULL DEFAULT '{}';

-- A routable agent is the pool's input, so this is the query shape the router runs per turn.
CREATE INDEX IF NOT EXISTS idx_agents_routable
  ON agents (tenant_id, id)
  WHERE deleted_at IS NULL AND routable AND status = 'published';

-- ---------------------------------------------------------------------------
-- 2. chat_sessions.routing_mode
-- ---------------------------------------------------------------------------

ALTER TABLE chat_sessions
  ADD COLUMN IF NOT EXISTS routing_mode TEXT NOT NULL DEFAULT 'fixed'
    CHECK (routing_mode IN ('auto', 'fixed'));

-- ---------------------------------------------------------------------------
-- 3. chat_messages route provenance
-- ---------------------------------------------------------------------------

-- `agents` is keyed by `(tenant_id, id)`, so the reference is the composite key. `SET NULL
-- (routed_agent_id)` keeps `tenant_id` (NOT NULL) intact when an agent is hard-deleted.
ALTER TABLE chat_messages
  ADD COLUMN IF NOT EXISTS routed_agent_id UUID NULL,
  ADD COLUMN IF NOT EXISTS route_step TEXT NULL,
  ADD COLUMN IF NOT EXISTS decision_id UUID NULL;

DO $$
BEGIN
  IF NOT EXISTS (
    SELECT 1 FROM pg_constraint WHERE conname = 'fk_chat_messages_routed_agent'
  ) THEN
    ALTER TABLE chat_messages
      ADD CONSTRAINT fk_chat_messages_routed_agent
      FOREIGN KEY (tenant_id, routed_agent_id)
      REFERENCES agents(tenant_id, id)
      ON DELETE SET NULL (routed_agent_id);
  END IF;
END $$;

-- ---------------------------------------------------------------------------
-- 4. decision_events — the audit log (§7 "Decision log")
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS decision_events (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  session_id UUID NOT NULL,
  user_id UUID NOT NULL REFERENCES users(id),
  policy_version INT NOT NULL,
  route_step TEXT,
  agent_ids UUID[] NOT NULL DEFAULT '{}',
  confidence REAL,
  policy_action TEXT,
  categories TEXT[] NOT NULL DEFAULT '{}',
  model TEXT NOT NULL,
  latency_ms INT,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_decision_events_session
    FOREIGN KEY (tenant_id, session_id)
    REFERENCES chat_sessions(tenant_id, id)
    ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_decision_events_session
  ON decision_events (tenant_id, session_id, created_at DESC);

ALTER TABLE decision_events ENABLE ROW LEVEL SECURITY;
ALTER TABLE decision_events FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS decision_events_isolation ON decision_events;
CREATE POLICY decision_events_isolation ON decision_events
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- Audit records are written once and read only: no UPDATE or DELETE grant, so a decision row can
-- never be rewritten after the fact.
GRANT SELECT, INSERT ON TABLE decision_events TO rantai_app;

-- ---------------------------------------------------------------------------
-- 5. Seed the Knowledge Chat card (§6: "Knowledge Chat becomes routable")
-- ---------------------------------------------------------------------------

-- Tenants provision their defaults lazily, so the code path in `default_agents.rs` carries the
-- same examples for tenants created after this migration; this backfills the ones that already
-- exist. Only rows still at the empty default are touched, so a tenant's own examples win.
UPDATE agent_versions v
   SET route_examples = ARRAY[
     'Apa kebijakan cuti kita?',
     'What does our travel policy say?',
     'Cari SOP pengadaan barang di knowledge base.',
     'Show me the onboarding checklist from our documents.'
   ]
 WHERE v.intended_purpose = 'default:knowledge-chat'
   AND cardinality(v.route_examples) = 0;

UPDATE agents a
   SET route_examples = ARRAY[
     'Apa kebijakan cuti kita?',
     'What does our travel policy say?',
     'Cari SOP pengadaan barang di knowledge base.',
     'Show me the onboarding checklist from our documents.'
   ]
 WHERE a.intended_purpose = 'default:knowledge-chat'
   AND cardinality(a.route_examples) = 0;
