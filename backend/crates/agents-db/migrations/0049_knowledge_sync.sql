-- Work `rantai-kb` still owes us, finished by the worker (`crates/agents-worker/src/kb_*.rs`):
-- deletions that did not go through, and documents that are still being indexed.
--
-- Until now both waited for somebody to call a route of the knowledge base, and a deleted base has
-- no routes.
--
-- All additive. The new columns have constant defaults, so no row is rewritten. The two indexes are
-- partial and hold only unfinished work.

-- ---------------------------------------------------------------------------
-- Deletions
-- ---------------------------------------------------------------------------

ALTER TABLE kb_deletion_outbox
  -- The end of the backoff. A person who asks for a reconcile does not wait for it.
  ADD COLUMN next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  -- Held by the one worker or request that is calling the service for this row.
  ADD COLUMN lease_until TIMESTAMPTZ,
  ADD COLUMN updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

CREATE INDEX idx_kb_deletion_outbox_tenant_id_next_attempt_at
  ON kb_deletion_outbox (tenant_id, next_attempt_at)
  WHERE completed_at IS NULL;

-- The worker has to find which tenants have work, so it may read every row. It changes them one
-- tenant at a time.
CREATE POLICY kb_deletion_outbox_maintenance_read ON kb_deletion_outbox
  FOR SELECT TO rantai_maintenance
  USING (true);
CREATE POLICY kb_deletion_outbox_maintenance_update ON kb_deletion_outbox
  FOR UPDATE TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT ON TABLE kb_deletion_outbox TO rantai_maintenance;
GRANT UPDATE (attempts, next_attempt_at, lease_until, last_error, completed_at, updated_at)
  ON TABLE kb_deletion_outbox TO rantai_maintenance;

-- ---------------------------------------------------------------------------
-- Documents that are being indexed
-- ---------------------------------------------------------------------------

ALTER TABLE kb_documents
  -- When the current job was started. It also tells two runs of one job apart, so an answer about
  -- the first cannot be stored as the result of the second. Documents that are stuck today start
  -- their time now.
  ADD COLUMN ingest_started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  -- Counts claims, so it also fences a worker whose lease has passed to another.
  ADD COLUMN ingest_poll_attempts INTEGER NOT NULL DEFAULT 0,
  ADD COLUMN ingest_next_poll_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  -- What the uploader asked for, kept so that a reindex can ask for it again.
  ADD COLUMN table_privacy TEXT;

CREATE INDEX idx_kb_documents_tenant_id_ingest_next_poll_at
  ON kb_documents (tenant_id, ingest_next_poll_at)
  WHERE status = 'indexing';

-- `kb_documents_isolation` already scopes every role to one tenant. This adds only the sight of
-- which documents are being indexed, and the column grants keep titles and text out of reach.
CREATE POLICY kb_documents_maintenance_indexing ON kb_documents
  FOR SELECT TO rantai_maintenance
  USING (status = 'indexing');

GRANT SELECT (tenant_id, id, status, external_doc_id, ingest_job_id, ingest_started_at,
              ingest_poll_attempts, ingest_next_poll_at)
  ON TABLE kb_documents TO rantai_maintenance;
GRANT UPDATE (status, error_message, ingest_poll_attempts, ingest_next_poll_at, updated_at)
  ON TABLE kb_documents TO rantai_maintenance;

-- A collection or document that a live row still names is not deleted.
GRANT SELECT (tenant_id, id, external_kb_id) ON TABLE knowledge_base_refs TO rantai_maintenance;
