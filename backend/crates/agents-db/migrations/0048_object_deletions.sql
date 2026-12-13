-- Deleting a file means deleting its stored bytes too (`crates/agents-worker/src/files.rs`).
--
-- The object store is not part of a database transaction, so the key is written here, by trigger, in
-- the transaction that removes or replaces the row. That holds for a handler, a cascade, the sweeper
-- and an operator's SQL alike. The worker deletes the object later and drops the row only once the
-- store has confirmed it.
--
-- All additive. The triggers need a brief lock on three tables and read no rows; nothing is
-- backfilled, and no index is built on an existing table.

-- No foreign key to `tenants`: a row has to outlive the tenant whose file it names.
CREATE TABLE object_deletions (
  id UUID PRIMARY KEY DEFAULT uuidv7(),
  tenant_id UUID NOT NULL,
  object_key TEXT NOT NULL,
  -- Counts claims, so it also fences a worker whose lease has passed to another.
  attempts INTEGER NOT NULL DEFAULT 0,
  -- When the row may be claimed: now for a new one, the end of the lease for a claimed one, and the
  -- end of the backoff for a failed one.
  next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  -- An error code, never a message: messages of the store repeat the key, which ends in a file name.
  last_error TEXT,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_object_deletions_tenant_id_next_attempt_at
  ON object_deletions (tenant_id, next_attempt_at);

ALTER TABLE object_deletions ENABLE ROW LEVEL SECURITY;
ALTER TABLE object_deletions FORCE ROW LEVEL SECURITY;

-- The trigger functions run as their owner, and a tenant's deletion sets no `app.tenant_id`.
CREATE POLICY object_deletions_trigger_insert ON object_deletions
  FOR INSERT TO CURRENT_USER
  WITH CHECK (true);

-- The server queues an uploaded object that no row ever named.
CREATE POLICY object_deletions_app_insert ON object_deletions
  FOR INSERT TO rantai_app
  WITH CHECK (tenant_id = app_tenant_id());

-- The sweeper has to find the rows of tenants that no longer exist, so it may read every row. It
-- changes them one tenant at a time, like its other tables.
CREATE POLICY object_deletions_maintenance_read ON object_deletions
  FOR SELECT TO rantai_maintenance
  USING (true);
CREATE POLICY object_deletions_maintenance_update ON object_deletions
  FOR UPDATE TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
CREATE POLICY object_deletions_maintenance_delete ON object_deletions
  FOR DELETE TO rantai_maintenance
  USING (tenant_id = app_tenant_id());

GRANT INSERT (tenant_id, object_key) ON TABLE object_deletions TO rantai_app;
GRANT SELECT, DELETE ON TABLE object_deletions TO rantai_maintenance;
GRANT UPDATE (attempts, next_attempt_at, last_error, updated_at)
  ON TABLE object_deletions TO rantai_maintenance;

-- ---------------------------------------------------------------------------
-- Triggers
-- ---------------------------------------------------------------------------

CREATE FUNCTION enqueue_object_deletion() RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
BEGIN
  INSERT INTO public.object_deletions (tenant_id, object_key)
  VALUES (OLD.tenant_id, OLD.object_key);
  RETURN NULL;
END;
$$;

-- An attachment also owns the rendered pages of its PDF.
CREATE FUNCTION enqueue_chat_attachment_deletion() RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_kept JSONB := '[]'::jsonb;
BEGIN
  IF TG_OP = 'UPDATE' THEN
    v_kept := jsonb_build_array(NEW.object_key) || NEW.visual_page_keys;
  END IF;
  INSERT INTO public.object_deletions (tenant_id, object_key)
  SELECT DISTINCT OLD.tenant_id, k.object_key
  FROM jsonb_array_elements_text(
    jsonb_build_array(OLD.object_key) || OLD.visual_page_keys
  ) AS k(object_key)
  WHERE k.object_key IS NOT NULL AND NOT v_kept ? k.object_key;
  RETURN NULL;
END;
$$;

REVOKE EXECUTE ON FUNCTION enqueue_object_deletion() FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION enqueue_chat_attachment_deletion() FROM PUBLIC;

CREATE TRIGGER trg_avatar_images_object_deleted
  AFTER DELETE ON avatar_images
  FOR EACH ROW EXECUTE FUNCTION enqueue_object_deletion();
CREATE TRIGGER trg_avatar_images_object_replaced
  AFTER UPDATE OF object_key ON avatar_images
  FOR EACH ROW WHEN (OLD.object_key IS DISTINCT FROM NEW.object_key)
  EXECUTE FUNCTION enqueue_object_deletion();

CREATE TRIGGER trg_project_files_object_deleted
  AFTER DELETE ON project_files
  FOR EACH ROW EXECUTE FUNCTION enqueue_object_deletion();
CREATE TRIGGER trg_project_files_object_replaced
  AFTER UPDATE OF object_key ON project_files
  FOR EACH ROW WHEN (OLD.object_key IS DISTINCT FROM NEW.object_key)
  EXECUTE FUNCTION enqueue_object_deletion();

CREATE TRIGGER trg_chat_attachments_object_deleted
  AFTER DELETE ON chat_attachments
  FOR EACH ROW EXECUTE FUNCTION enqueue_chat_attachment_deletion();
CREATE TRIGGER trg_chat_attachments_object_replaced
  AFTER UPDATE OF object_key, visual_page_keys ON chat_attachments
  FOR EACH ROW WHEN (
    OLD.object_key IS DISTINCT FROM NEW.object_key
    OR OLD.visual_page_keys IS DISTINCT FROM NEW.visual_page_keys
  )
  EXECUTE FUNCTION enqueue_chat_attachment_deletion();

-- ---------------------------------------------------------------------------
-- Which store the keys belong to
-- ---------------------------------------------------------------------------

-- A missing object counts as deleted, so a worker pointed at the wrong store would empty this queue
-- and delete nothing. The server writes this id into the store it uses; the worker deletes only from
-- a store that holds it.
CREATE TABLE object_store_identities (
  is_current BOOLEAN PRIMARY KEY DEFAULT true CHECK (is_current),
  store_id UUID NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

GRANT SELECT, INSERT, UPDATE ON TABLE object_store_identities TO rantai_app;
GRANT SELECT ON TABLE object_store_identities TO rantai_maintenance;

-- ---------------------------------------------------------------------------
-- What the sweeper reads and deletes
-- ---------------------------------------------------------------------------

-- Column grants keep file names and extracted text out of the maintenance role's reach. The existing
-- policies on these tables already scope every role to one tenant per transaction.
GRANT DELETE ON TABLE chat_attachments, avatar_images, project_files TO rantai_maintenance;
GRANT SELECT (tenant_id, id, user_id, chat_id, object_key, visual_page_keys, expires_at)
  ON TABLE chat_attachments TO rantai_maintenance;
GRANT SELECT (tenant_id, id, agent_id, object_key) ON TABLE avatar_images TO rantai_maintenance;
GRANT SELECT (tenant_id, id, project_id, object_key) ON TABLE project_files TO rantai_maintenance;
GRANT SELECT (tenant_id, id, deleted_at) ON TABLE agents, projects TO rantai_maintenance;
GRANT SELECT (tenant_id, session_id, attachments) ON TABLE chat_messages TO rantai_maintenance;
GRANT SELECT (tenant_id, legal_hold) ON TABLE tenant_retention_policies TO rantai_maintenance;
