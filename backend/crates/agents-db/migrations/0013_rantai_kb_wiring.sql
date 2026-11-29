-- RantAI Agents v2 — Track 1: RantAI-KB Full Capabilities Wiring
-- Adds backend tracking (`local` vs `rantai_kb`), remote document/job mapping,
-- versioned document metadata (`doc_key`, `doc_version`, effective dates), and document ACLs.

ALTER TABLE knowledge_base_refs
  ADD COLUMN IF NOT EXISTS backend_kind TEXT NOT NULL DEFAULT 'local'
    CHECK (backend_kind IN ('local', 'rantai_kb'));

ALTER TABLE kb_documents
  ADD COLUMN IF NOT EXISTS external_doc_id TEXT,
  ADD COLUMN IF NOT EXISTS ingest_job_id TEXT,
  ADD COLUMN IF NOT EXISTS doc_key TEXT,
  ADD COLUMN IF NOT EXISTS doc_version TEXT,
  ADD COLUMN IF NOT EXISTS effective_from TIMESTAMPTZ,
  ADD COLUMN IF NOT EXISTS effective_to TIMESTAMPTZ,
  ADD COLUMN IF NOT EXISTS acl_principals TEXT[] NOT NULL DEFAULT '{}';

CREATE INDEX IF NOT EXISTS idx_kb_documents_external_doc
  ON kb_documents (tenant_id, kb_id, external_doc_id)
  WHERE external_doc_id IS NOT NULL;
