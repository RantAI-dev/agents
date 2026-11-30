-- RantAI Agents v2 — Projects SOTA Layer (Group Projects, Reusable Context, Linked KBs, Memory Toggle)
-- 1. Adds nullable org_unit_id (Group Project scope) and use_account_memory toggle on projects.
-- 2. Backfills owner Admin resource grants on existing projects.
-- 3. Fixes chat_sessions -> projects FK so physical purge sets ONLY project_id = NULL (keeps tenant_id).
-- 4. Extends project_files with source_kind, uploader, extracted_text, token_estimate, and status.
-- 5. Adds FORCE-RLS project_knowledge_bases association table.

ALTER TABLE projects
  ADD COLUMN IF NOT EXISTS org_unit_id UUID,
  ADD COLUMN IF NOT EXISTS use_account_memory BOOLEAN NOT NULL DEFAULT false;

DO $$
BEGIN
  IF NOT EXISTS (
    SELECT 1 FROM pg_constraint WHERE conname = 'fk_projects_org_unit'
  ) THEN
    ALTER TABLE projects
      ADD CONSTRAINT fk_projects_org_unit
      FOREIGN KEY (tenant_id, org_unit_id)
      REFERENCES org_units(tenant_id, id)
      ON DELETE SET NULL (org_unit_id);
  END IF;
END $$;

CREATE INDEX IF NOT EXISTS idx_projects_tenant_org_unit
  ON projects (tenant_id, org_unit_id)
  WHERE deleted_at IS NULL AND org_unit_id IS NOT NULL;

-- Backfill creator Admin grants on any legacy rows inserted directly without a grant.
INSERT INTO resource_grants (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level)
SELECT p.id, p.tenant_id, 'project', p.id, 'user', p.owner_user_id, 'admin'
FROM projects p
WHERE NOT EXISTS (
  SELECT 1 FROM resource_grants g
  WHERE g.tenant_id = p.tenant_id
    AND g.resource_kind = 'project'
    AND g.resource_id = p.id
    AND g.principal_kind = 'user'
    AND g.principal_id = p.owner_user_id
)
ON CONFLICT DO NOTHING;

-- Fix composite FK on chat_sessions so deleting a project row nulls ONLY project_id (PG15+ syntax).
ALTER TABLE chat_sessions DROP CONSTRAINT IF EXISTS fk_chat_sessions_project;
ALTER TABLE chat_sessions
  ADD CONSTRAINT fk_chat_sessions_project
  FOREIGN KEY (tenant_id, project_id)
  REFERENCES projects(tenant_id, id)
  ON DELETE SET NULL (project_id);

-- Extend project_files for uploaded files (PDF/DOCX/TXT/code/images) & pasted text snippets.
ALTER TABLE project_files
  ADD COLUMN IF NOT EXISTS uploaded_by_user_id UUID REFERENCES users(id),
  ADD COLUMN IF NOT EXISTS source_kind TEXT NOT NULL DEFAULT 'file'
    CHECK (source_kind IN ('file', 'text')),
  ADD COLUMN IF NOT EXISTS extracted_text TEXT NOT NULL DEFAULT '',
  ADD COLUMN IF NOT EXISTS token_estimate INTEGER NOT NULL DEFAULT 0
    CHECK (token_estimate >= 0),
  ADD COLUMN IF NOT EXISTS status TEXT NOT NULL DEFAULT 'ready'
    CHECK (status IN ('ready', 'failed')),
  ADD COLUMN IF NOT EXISTS error_message TEXT;

CREATE INDEX IF NOT EXISTS idx_project_files_project_created
  ON project_files (tenant_id, project_id, created_at DESC);

-- Project <-> Knowledge Base links (FORCE RLS, composite tenant FKs).
CREATE TABLE IF NOT EXISTS project_knowledge_bases (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  project_id UUID NOT NULL,
  kb_id UUID NOT NULL,
  linked_by_user_id UUID NOT NULL REFERENCES users(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, project_id, kb_id),
  CONSTRAINT fk_project_kbs_project
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_project_kbs_kb
    FOREIGN KEY (tenant_id, kb_id) REFERENCES knowledge_base_refs(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_project_kbs_project
  ON project_knowledge_bases (tenant_id, project_id, created_at DESC);

ALTER TABLE project_knowledge_bases ENABLE ROW LEVEL SECURITY;
ALTER TABLE project_knowledge_bases FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS project_knowledge_bases_isolation ON project_knowledge_bases;
CREATE POLICY project_knowledge_bases_isolation ON project_knowledge_bases
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS project_knowledge_bases_maintenance ON project_knowledge_bases;
CREATE POLICY project_knowledge_bases_maintenance ON project_knowledge_bases
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE project_knowledge_bases TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE project_knowledge_bases TO rantai_maintenance;
