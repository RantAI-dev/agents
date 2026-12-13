-- What a knowledge base and the file sweep still lost: the working copy of a document while it is
-- indexed again, copies known only by their job, files of a turn that is still running, and keys of
-- a store that was replaced.
--
-- All additive. No default is volatile, so no existing row is rewritten, and no index is built on an
-- existing table.

-- ---------------------------------------------------------------------------
-- Documents
-- ---------------------------------------------------------------------------

ALTER TABLE kb_documents
  -- The copy that is being indexed to take the place of `external_doc_id`, which is served until
  -- then. `ingest_job_id` is the job of this one.
  ADD COLUMN replacement_doc_id TEXT,
  -- The document was ready when its replacement was started, so it is ready again if that fails.
  ADD COLUMN replaces_ready BOOLEAN NOT NULL DEFAULT false,
  -- The last replacement that failed. Whoever still asks about that job gets its end from this row.
  ADD COLUMN replacement_failed_job_id TEXT,
  -- Whether `content_text` is the whole text or only its beginning. NULL: stored before this column.
  ADD COLUMN is_text_complete BOOLEAN;

-- The worker ends a replacement, which moves ids between these columns.
GRANT SELECT (kb_id, replacement_doc_id, replaces_ready) ON TABLE kb_documents
  TO rantai_maintenance;
GRANT UPDATE (external_doc_id, ingest_job_id, replacement_doc_id, replaces_ready,
              replacement_failed_job_id)
  ON TABLE kb_documents TO rantai_maintenance;

-- ---------------------------------------------------------------------------
-- Deletions at the knowledge service
-- ---------------------------------------------------------------------------

-- For a document whose remote id was never stored; the worker asks the job which one it is.
ALTER TABLE kb_deletion_outbox ADD COLUMN external_job_id TEXT;

CREATE POLICY kb_deletion_outbox_maintenance_insert ON kb_deletion_outbox
  FOR INSERT TO rantai_maintenance
  WITH CHECK (tenant_id = app_tenant_id());

GRANT INSERT (id, tenant_id, resource_kind, local_id, kb_id, external_kb_id, external_doc_id,
              external_job_id)
  ON TABLE kb_deletion_outbox TO rantai_maintenance;

-- ---------------------------------------------------------------------------
-- Files of a running turn
-- ---------------------------------------------------------------------------

-- Set when a turn accepts a file, whose reference is stored only when the turn ends. It is a time
-- and not a flag, so a turn that crashed lets go of its files.
ALTER TABLE chat_attachments ADD COLUMN reserved_until TIMESTAMPTZ;

GRANT SELECT (reserved_until) ON TABLE chat_attachments TO rantai_maintenance;

-- ---------------------------------------------------------------------------
-- Which store a deletion is for
-- ---------------------------------------------------------------------------

CREATE FUNCTION current_object_store_id() RETURNS UUID
LANGUAGE sql
STABLE
SET search_path = public, pg_temp
AS $$
  SELECT store_id FROM public.object_store_identities
$$;

REVOKE EXECUTE ON FUNCTION current_object_store_id() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION current_object_store_id() TO rantai_app, rantai_maintenance;

-- A missing object counts as deleted, so a key is finished only against the store it was queued
-- for. Keys that wait today belong to the store of today; NULL means that no server has registered
-- one yet.
ALTER TABLE object_deletions ADD COLUMN store_id UUID DEFAULT current_object_store_id();

CREATE POLICY object_deletions_trigger_read ON object_deletions
  FOR SELECT TO CURRENT_USER
  USING (true);
CREATE POLICY object_deletions_trigger_update ON object_deletions
  FOR UPDATE TO CURRENT_USER
  USING (store_id IS NULL)
  WITH CHECK (true);

-- The first store to be registered is the one those keys were written to.
CREATE FUNCTION adopt_object_deletions() RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
BEGIN
  UPDATE public.object_deletions SET store_id = NEW.store_id WHERE store_id IS NULL;
  RETURN NULL;
END;
$$;

REVOKE EXECUTE ON FUNCTION adopt_object_deletions() FROM PUBLIC;

CREATE TRIGGER trg_object_store_identities_registered
  AFTER INSERT ON object_store_identities
  FOR EACH ROW EXECUTE FUNCTION adopt_object_deletions();
