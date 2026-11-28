-- RantAI Agents v2 — M2 Workspace, Projects, Durable Chat Runs, 3-Level Memory & Incognito
-- Enforces FORCE RLS (USING + WITH CHECK), composite (tenant_id, id) FKs, DB-immutable
-- is_incognito trigger, high-churn fillfactor/autovacuum, and pgvector 0.8 halfvec indexes.

-- =============================================================================
-- 1. Projects & Project Files
-- =============================================================================
CREATE TABLE projects (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  owner_user_id UUID NOT NULL REFERENCES users(id),
  name TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  instructions TEXT NOT NULL DEFAULT '',
  deleted_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

CREATE INDEX idx_projects_tenant_active ON projects (tenant_id, id DESC) WHERE deleted_at IS NULL;

ALTER TABLE projects ENABLE ROW LEVEL SECURITY;
ALTER TABLE projects FORCE ROW LEVEL SECURITY;
CREATE POLICY projects_isolation ON projects
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE project_files (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  project_id UUID NOT NULL,
  filename TEXT NOT NULL,
  content_type TEXT NOT NULL,
  size_bytes BIGINT NOT NULL CHECK (size_bytes >= 0),
  object_key TEXT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_project_files_project
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE project_files ENABLE ROW LEVEL SECURITY;
ALTER TABLE project_files FORCE ROW LEVEL SECURITY;
CREATE POLICY project_files_isolation ON project_files
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- =============================================================================
-- 2. Chat Sessions (DB-Immutable Incognito + pgvector 0.8 halfvec search), Messages & Runs
-- =============================================================================
CREATE TABLE chat_sessions (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  user_id UUID NOT NULL REFERENCES users(id),
  project_id UUID,
  title TEXT NOT NULL DEFAULT '',
  is_incognito BOOLEAN NOT NULL DEFAULT false,
  expires_at TIMESTAMPTZ,
  summary_text TEXT,
  summary_tsv TSVECTOR,
  summary_vec HALFVEC(1536),
  deleted_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_chat_sessions_project
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id, id) ON DELETE SET NULL,
  CONSTRAINT chk_incognito_never_indexed
    CHECK (NOT is_incognito OR (summary_tsv IS NULL AND summary_vec IS NULL))
);

CREATE INDEX idx_chat_sessions_tenant_user
  ON chat_sessions (tenant_id, user_id, updated_at DESC, id DESC)
  WHERE deleted_at IS NULL AND NOT is_incognito;

CREATE INDEX idx_chat_sessions_summary_tsv
  ON chat_sessions USING GIN (summary_tsv)
  WHERE NOT is_incognito AND deleted_at IS NULL;

CREATE INDEX idx_chat_sessions_summary_vec
  ON chat_sessions USING hnsw (summary_vec halfvec_cosine_ops)
  WHERE NOT is_incognito AND deleted_at IS NULL AND summary_vec IS NOT NULL;

CREATE OR REPLACE FUNCTION enforce_incognito_immutability() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
  IF TG_OP = 'UPDATE' AND OLD.is_incognito IS DISTINCT FROM NEW.is_incognito THEN
    RAISE EXCEPTION 'chat_sessions.is_incognito is immutable once created';
  END IF;
  IF NEW.is_incognito THEN
    NEW.summary_tsv := NULL;
    NEW.summary_vec := NULL;
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER trg_chat_sessions_incognito_immutable
  BEFORE INSERT OR UPDATE ON chat_sessions
  FOR EACH ROW EXECUTE FUNCTION enforce_incognito_immutability();

ALTER TABLE chat_sessions ENABLE ROW LEVEL SECURITY;
ALTER TABLE chat_sessions FORCE ROW LEVEL SECURITY;
CREATE POLICY chat_sessions_isolation ON chat_sessions
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE chat_messages (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  session_id UUID NOT NULL,
  seq BIGINT NOT NULL CHECK (seq > 0),
  role TEXT NOT NULL CHECK (role IN ('system', 'user', 'assistant', 'tool')),
  content JSONB NOT NULL,
  exclude_from_memory BOOLEAN NOT NULL DEFAULT false,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, session_id, seq),
  CONSTRAINT fk_chat_messages_session
    FOREIGN KEY (tenant_id, session_id) REFERENCES chat_sessions(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE chat_messages ENABLE ROW LEVEL SECURITY;
ALTER TABLE chat_messages FORCE ROW LEVEL SECURITY;
CREATE POLICY chat_messages_isolation ON chat_messages
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE chat_runs (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  session_id UUID NOT NULL,
  user_id UUID NOT NULL REFERENCES users(id),
  status TEXT NOT NULL CHECK (status IN ('queued', 'running', 'completed', 'failed', 'cancelled')),
  lease_until TIMESTAMPTZ,
  checkpoint_tokens BIGINT NOT NULL DEFAULT 0,
  last_seq BIGINT NOT NULL DEFAULT 0,
  otel_trace_ctx TEXT,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_chat_runs_session
    FOREIGN KEY (tenant_id, session_id) REFERENCES chat_sessions(tenant_id, id) ON DELETE CASCADE
) WITH (fillfactor = 80, autovacuum_vacuum_scale_factor = 0.02, autovacuum_analyze_scale_factor = 0.01);

CREATE INDEX idx_chat_runs_tenant_session ON chat_runs (tenant_id, session_id, id DESC);

ALTER TABLE chat_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE chat_runs FORCE ROW LEVEL SECURITY;
CREATE POLICY chat_runs_isolation ON chat_runs
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- =============================================================================
-- 3. User Personalization & 3-Level Siloed Memory Entries
-- =============================================================================
CREATE TABLE user_personalization (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  user_id UUID NOT NULL REFERENCES users(id),
  display_role TEXT NOT NULL DEFAULT '',
  style_preferences TEXT NOT NULL DEFAULT '',
  memory_enabled BOOLEAN NOT NULL DEFAULT true,
  sensitive_topics_enabled BOOLEAN NOT NULL DEFAULT false,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, user_id)
);

ALTER TABLE user_personalization ENABLE ROW LEVEL SECURITY;
ALTER TABLE user_personalization FORCE ROW LEVEL SECURITY;
CREATE POLICY user_personalization_isolation ON user_personalization
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE memory_entries (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  user_id UUID NOT NULL REFERENCES users(id),
  project_id UUID,
  source TEXT NOT NULL CHECK (source IN ('auto', 'manual')),
  content TEXT NOT NULL,
  source_message_ids UUID[] NOT NULL DEFAULT '{}',
  valid_from TIMESTAMPTZ NOT NULL DEFAULT now(),
  superseded_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_memory_entries_project
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX idx_memory_entries_active
  ON memory_entries (tenant_id, user_id, project_id, id DESC)
  WHERE superseded_at IS NULL;

ALTER TABLE memory_entries ENABLE ROW LEVEL SECURITY;
ALTER TABLE memory_entries FORCE ROW LEVEL SECURITY;
CREATE POLICY memory_entries_isolation ON memory_entries
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE
  projects,
  project_files,
  chat_sessions,
  chat_messages,
  chat_runs,
  user_personalization,
  memory_entries
TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE chat_sessions, chat_runs TO rantai_maintenance;
