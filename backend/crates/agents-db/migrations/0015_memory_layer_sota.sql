-- RantAI Agents v2 — SOTA Claude-Parity Memory Layer & Async Outbox
-- Upgrades memory_entries into structured 5-section memory notes (you, topics, areas, people, projects)
-- with FTS + pgvector halfvec indexes, strict section/project integrity, real past-chat & pause
-- toggles on user_personalization, and a FORCE-RLS transactional outbox for async synthesis.

-- =============================================================================
-- 1. Personalization Controls (Reference Past Chats + Pause Learning)
-- =============================================================================
ALTER TABLE user_personalization
  ADD COLUMN IF NOT EXISTS reference_past_chats_enabled BOOLEAN NOT NULL DEFAULT true,
  ADD COLUMN IF NOT EXISTS memory_paused BOOLEAN NOT NULL DEFAULT false;

-- =============================================================================
-- 2. Structured 5-Section Memory Notes
-- =============================================================================
ALTER TABLE memory_entries
  ADD COLUMN IF NOT EXISTS section TEXT NOT NULL DEFAULT 'topics',
  ADD COLUMN IF NOT EXISTS slug TEXT NOT NULL DEFAULT '',
  ADD COLUMN IF NOT EXISTS title TEXT NOT NULL DEFAULT '',
  ADD COLUMN IF NOT EXISTS summary TEXT NOT NULL DEFAULT '',
  ADD COLUMN IF NOT EXISTS pinned BOOLEAN NOT NULL DEFAULT false,
  ADD COLUMN IF NOT EXISTS is_sensitive BOOLEAN NOT NULL DEFAULT false,
  ADD COLUMN IF NOT EXISTS source_chat_id UUID,
  ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  ADD COLUMN IF NOT EXISTS embedding HALFVEC(1536);

-- Backfill existing rows cleanly inside this migration transaction (table has FORCE RLS).
ALTER TABLE memory_entries NO FORCE ROW LEVEL SECURITY;

UPDATE memory_entries
SET
  section = CASE WHEN project_id IS NOT NULL THEN 'projects' ELSE 'topics' END,
  slug = CASE WHEN slug = '' THEN 'note-' || replace(id::text, '-', '') ELSE slug END,
  title = CASE
    WHEN title = '' THEN left(trim(regexp_replace(content, '\s+', ' ', 'g')), 64)
    ELSE title
  END,
  summary = CASE
    WHEN summary = '' THEN left(trim(regexp_replace(content, '\s+', ' ', 'g')), 140)
    ELSE summary
  END,
  updated_at = COALESCE(updated_at, created_at)
WHERE slug = '' OR title = '' OR (project_id IS NOT NULL AND section <> 'projects');

ALTER TABLE memory_entries FORCE ROW LEVEL SECURITY;

ALTER TABLE memory_entries
  DROP CONSTRAINT IF EXISTS chk_memory_entries_section,
  ADD CONSTRAINT chk_memory_entries_section
    CHECK (section IN ('you', 'topics', 'areas', 'people', 'projects'));

ALTER TABLE memory_entries
  DROP CONSTRAINT IF EXISTS chk_memory_entries_section_project,
  ADD CONSTRAINT chk_memory_entries_section_project
    CHECK ((section = 'projects' AND project_id IS NOT NULL) OR (section <> 'projects' AND project_id IS NULL));

ALTER TABLE memory_entries
  DROP CONSTRAINT IF EXISTS fk_memory_entries_source_chat,
  ADD CONSTRAINT fk_memory_entries_source_chat
    FOREIGN KEY (tenant_id, source_chat_id) REFERENCES chat_sessions(tenant_id, id) ON DELETE SET NULL;

-- Generated FTS column for lexical + hybrid RRF retrieval.
ALTER TABLE memory_entries
  ADD COLUMN IF NOT EXISTS tsv TSVECTOR
    GENERATED ALWAYS AS (
      to_tsvector(
        'simple',
        coalesce(title, '') || ' ' || coalesce(summary, '') || ' ' || coalesce(content, '')
      )
    ) STORED;

CREATE UNIQUE INDEX IF NOT EXISTS idx_memory_entries_active_slug
  ON memory_entries (
    tenant_id,
    user_id,
    COALESCE(project_id, '00000000-0000-0000-0000-000000000000'::uuid),
    section,
    slug
  )
  WHERE superseded_at IS NULL AND slug <> '';

CREATE INDEX IF NOT EXISTS idx_memory_entries_tsv
  ON memory_entries USING GIN (tsv)
  WHERE superseded_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_memory_entries_embedding
  ON memory_entries USING hnsw (embedding halfvec_cosine_ops)
  WHERE superseded_at IS NULL AND embedding IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_memory_entries_section_updated
  ON memory_entries (tenant_id, user_id, section, pinned DESC, updated_at DESC)
  WHERE superseded_at IS NULL;

-- =============================================================================
-- 3. Transactional Outbox for Async Memory Synthesis (FORCE RLS)
-- =============================================================================
CREATE TABLE IF NOT EXISTS memory_extraction_jobs (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  user_id UUID NOT NULL REFERENCES users(id),
  session_id UUID NOT NULL,
  project_id UUID,
  message_id UUID NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending'
    CHECK (status IN ('pending', 'processing', 'done', 'failed', 'skipped')),
  attempts INT NOT NULL DEFAULT 0 CHECK (attempts >= 0),
  last_error TEXT NOT NULL DEFAULT '',
  available_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  processed_at TIMESTAMPTZ,
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, message_id),
  CONSTRAINT fk_memory_jobs_session
    FOREIGN KEY (tenant_id, session_id) REFERENCES chat_sessions(tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_memory_jobs_project
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_memory_extraction_jobs_pending
  ON memory_extraction_jobs (tenant_id, user_id, available_at ASC)
  WHERE status = 'pending';

ALTER TABLE memory_extraction_jobs ENABLE ROW LEVEL SECURITY;
ALTER TABLE memory_extraction_jobs FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS memory_extraction_jobs_isolation ON memory_extraction_jobs;
CREATE POLICY memory_extraction_jobs_isolation ON memory_extraction_jobs
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id() AND user_id = app_user_id())
  WITH CHECK (tenant_id = app_tenant_id() AND user_id = app_user_id());

DROP POLICY IF EXISTS memory_extraction_jobs_maintenance ON memory_extraction_jobs;
CREATE POLICY memory_extraction_jobs_maintenance ON memory_extraction_jobs
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE memory_extraction_jobs TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE memory_extraction_jobs TO rantai_maintenance;
