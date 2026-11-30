-- RantAI Agents v2 — Knowledge Wave 1: KB Security & Grants
-- 1. Server-owned KB ownership (`owner_user_id`), backfilled from the creator's Admin grant.
-- 2. One remote `rantai-kb` collection can never be bound by two tenants.
-- 3. P0 availability cap on `kb_documents.page_count` (2000) enforced in the database.

ALTER TABLE knowledge_base_refs
  ADD COLUMN IF NOT EXISTS owner_user_id UUID REFERENCES users(id);

CREATE INDEX IF NOT EXISTS idx_kb_refs_tenant_owner
  ON knowledge_base_refs (tenant_id, owner_user_id)
  WHERE owner_user_id IS NOT NULL;

-- Backfill from the creator grant written by `grant_creator` on every KB insert. DISTINCT ON
-- makes the pick deterministic when a legacy KB carries more than one Admin grant.
UPDATE knowledge_base_refs k
SET owner_user_id = pick.principal_id
FROM (
  SELECT DISTINCT ON (g.tenant_id, g.resource_id)
         g.tenant_id, g.resource_id, g.principal_id
  FROM resource_grants g
  WHERE g.resource_kind = 'kb'
    AND g.principal_kind = 'user'
    AND g.access_level = 'admin'
  ORDER BY g.tenant_id, g.resource_id, g.created_at ASC, g.id ASC
) pick
WHERE k.tenant_id = pick.tenant_id
  AND k.id = pick.resource_id
  AND k.owner_user_id IS NULL;

-- The remote collection id is the real security boundary: two tenants binding the same
-- `rantai-kb` collection would read each other's chunks through the upstream search.
CREATE UNIQUE INDEX IF NOT EXISTS uq_kb_refs_remote_external
  ON knowledge_base_refs (external_kb_id)
  WHERE backend_kind = 'rantai_kb';

UPDATE kb_documents SET page_count = 2000 WHERE page_count > 2000;

DO $$
BEGIN
  IF NOT EXISTS (
    SELECT 1 FROM pg_constraint WHERE conname = 'chk_kb_documents_page_count_cap'
  ) THEN
    ALTER TABLE kb_documents
      ADD CONSTRAINT chk_kb_documents_page_count_cap
      CHECK (page_count >= 1 AND page_count <= 2000);
  END IF;
END $$;
