-- Whether an answer helped the person who asked, and why not. The people who run an agent read the
-- counts only: no chat text and no rater is ever part of them.

ALTER TABLE chat_messages ADD COLUMN agent_version_id UUID;
COMMENT ON COLUMN chat_messages.agent_version_id IS
  'The published version that finished this answer. NULL on questions, on answers that failed, were stopped or were withheld, and on rows older than this column. Only an answer with a version can be scored.';

-- Lets a score name a version and its agent together.
ALTER TABLE agent_versions
  ADD CONSTRAINT agent_versions_tenant_agent_id_key UNIQUE (tenant_id, agent_id, id);

CREATE TABLE answer_scores (
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  -- One score per answer: a chat has one reader, so a rater column would only repeat its owner.
  message_id UUID NOT NULL,
  agent_id UUID NOT NULL,
  agent_version_id UUID NOT NULL,
  helpful BOOLEAN NOT NULL,
  reason TEXT CHECK (reason IN ('inaccurate', 'wrong_language', 'too_long', 'other')),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, message_id),
  CONSTRAINT answer_scores_reason_only_when_not_helpful CHECK (NOT helpful OR reason IS NULL),
  CONSTRAINT fk_answer_scores_message
    FOREIGN KEY (tenant_id, message_id) REFERENCES chat_messages(tenant_id, id) ON DELETE CASCADE,
  -- Never one agent's score on another agent's version.
  CONSTRAINT fk_answer_scores_agent_version
    FOREIGN KEY (tenant_id, agent_id, agent_version_id)
    REFERENCES agent_versions(tenant_id, agent_id, id) ON DELETE CASCADE
);
CREATE INDEX idx_answer_scores_agent ON answer_scores (tenant_id, agent_id, created_at DESC);

ALTER TABLE answer_scores ENABLE ROW LEVEL SECURITY;
ALTER TABLE answer_scores FORCE ROW LEVEL SECURITY;
CREATE POLICY answer_scores_isolation ON answer_scores
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE answer_scores TO rantai_app;
