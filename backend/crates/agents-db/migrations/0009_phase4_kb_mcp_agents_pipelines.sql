-- RantAI Agents v2 — Phase 4: Full Agent Editor config, Knowledge Base Documents (FTS/RAG),
-- Chat Agent & Citations persistence, Prism live body content, and Pipelines tables.
-- Every tenant table enforces FORCE ROW LEVEL SECURITY (USING + WITH CHECK) and composite FKs.

-- =============================================================================
-- 1. Agent Editor fields (General, Knowledge, Tools, Advanced, Draft/Publish)
-- =============================================================================
ALTER TABLE agents
  ADD COLUMN IF NOT EXISTS model_id TEXT NOT NULL DEFAULT 'auto',
  ADD COLUMN IF NOT EXISTS opening_questions JSONB NOT NULL DEFAULT '[]'::jsonb,
  ADD COLUMN IF NOT EXISTS cite_sources BOOLEAN NOT NULL DEFAULT true,
  ADD COLUMN IF NOT EXISTS only_from_sources BOOLEAN NOT NULL DEFAULT false,
  ADD COLUMN IF NOT EXISTS memory_enabled BOOLEAN NOT NULL DEFAULT true,
  ADD COLUMN IF NOT EXISTS answer_length TEXT NOT NULL DEFAULT 'balanced'
    CHECK (answer_length IN ('short', 'balanced', 'thorough')),
  ADD COLUMN IF NOT EXISTS refused_topics TEXT NOT NULL DEFAULT '',
  ADD COLUMN IF NOT EXISTS status TEXT NOT NULL DEFAULT 'published'
    CHECK (status IN ('draft', 'published')),
  ADD COLUMN IF NOT EXISTS kb_ids UUID[] NOT NULL DEFAULT '{}',
  ADD COLUMN IF NOT EXISTS tool_ids UUID[] NOT NULL DEFAULT '{}';

-- =============================================================================
-- 2. Chat Sessions (optional Agent binding) & Messages (grounded Citations)
-- =============================================================================
ALTER TABLE chat_sessions
  ADD COLUMN IF NOT EXISTS agent_id UUID;

DO $$
BEGIN
  IF NOT EXISTS (
    SELECT 1 FROM pg_constraint WHERE conname = 'fk_chat_sessions_agent'
  ) THEN
    ALTER TABLE chat_sessions
      ADD CONSTRAINT fk_chat_sessions_agent
      FOREIGN KEY (tenant_id, agent_id)
      REFERENCES agents(tenant_id, id)
      ON DELETE SET NULL;
  END IF;
END $$;

ALTER TABLE chat_messages
  ADD COLUMN IF NOT EXISTS citations JSONB NOT NULL DEFAULT '[]'::jsonb;

-- =============================================================================
-- 3. Prism Versions live body content for Studio preview & data-rid patching
-- =============================================================================
ALTER TABLE prism_versions
  ADD COLUMN IF NOT EXISTS body_content TEXT NOT NULL DEFAULT '';

-- =============================================================================
-- 4. Knowledge Base descriptions & Documents (tenant-isolated FTS + Citations)
-- =============================================================================
ALTER TABLE knowledge_base_refs
  ADD COLUMN IF NOT EXISTS description TEXT NOT NULL DEFAULT '';

ALTER TABLE mcp_tools
  ADD COLUMN IF NOT EXISTS description TEXT NOT NULL DEFAULT '';

CREATE TABLE IF NOT EXISTS kb_documents (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  kb_id UUID NOT NULL,
  title TEXT NOT NULL,
  source_type TEXT NOT NULL DEFAULT 'document'
    CHECK (source_type IN ('document', 'markdown', 'web', 'note')),
  filename TEXT NOT NULL DEFAULT '',
  content_text TEXT NOT NULL,
  page_count INTEGER NOT NULL DEFAULT 1 CHECK (page_count >= 1),
  status TEXT NOT NULL DEFAULT 'ready'
    CHECK (status IN ('indexing', 'ready', 'failed')),
  error_message TEXT,
  content_tsv TSVECTOR GENERATED ALWAYS AS (
    to_tsvector('simple', coalesce(title, '') || ' ' || coalesce(content_text, ''))
  ) STORED,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_kb_documents_kb
    FOREIGN KEY (tenant_id, kb_id) REFERENCES knowledge_base_refs(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_kb_documents_kb
  ON kb_documents (tenant_id, kb_id, id DESC);
CREATE INDEX IF NOT EXISTS idx_kb_documents_tsv
  ON kb_documents USING GIN (content_tsv)
  WHERE status = 'ready';

ALTER TABLE kb_documents ENABLE ROW LEVEL SECURITY;
ALTER TABLE kb_documents FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS kb_documents_isolation ON kb_documents;
CREATE POLICY kb_documents_isolation ON kb_documents
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- =============================================================================
-- 5. Agent-Native Pipelines & Runs
-- =============================================================================
CREATE TABLE IF NOT EXISTS pipelines (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  owner_user_id UUID NOT NULL REFERENCES users(id),
  name TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  steps_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  version INTEGER NOT NULL DEFAULT 1,
  deleted_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

CREATE INDEX IF NOT EXISTS idx_pipelines_tenant_active
  ON pipelines (tenant_id, id DESC) WHERE deleted_at IS NULL;

ALTER TABLE pipelines ENABLE ROW LEVEL SECURITY;
ALTER TABLE pipelines FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS pipelines_isolation ON pipelines;
CREATE POLICY pipelines_isolation ON pipelines
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE IF NOT EXISTS pipeline_runs (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  pipeline_id UUID NOT NULL,
  actor_user_id UUID NOT NULL REFERENCES users(id),
  status TEXT NOT NULL
    CHECK (status IN ('pending', 'awaiting_approval', 'running', 'succeeded', 'failed', 'cancelled')),
  step_states_json JSONB NOT NULL DEFAULT '[]'::jsonb,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_pipeline_runs_pipeline
    FOREIGN KEY (tenant_id, pipeline_id) REFERENCES pipelines(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_pipeline_runs_pipeline
  ON pipeline_runs (tenant_id, pipeline_id, id DESC);

ALTER TABLE pipeline_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE pipeline_runs FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS pipeline_runs_isolation ON pipeline_runs;
CREATE POLICY pipeline_runs_isolation ON pipeline_runs
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- =============================================================================
-- 6. Least-privilege grants to rantai_app
-- =============================================================================
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE
  kb_documents,
  pipelines,
  pipeline_runs
TO rantai_app;
