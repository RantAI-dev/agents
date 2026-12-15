-- Which saved version a Prism shows: only a version that passed its check, an unchecked source
-- kind, or a person's own save (including when the checker could not run). AI-made versions are
-- marked so an AI edit is never published merely because it was saved.

ALTER TABLE prism_versions
  ADD COLUMN IF NOT EXISTS origin TEXT NOT NULL DEFAULT 'person'
    CHECK (origin IN ('person', 'ai'));

-- The newest publishable version, or NULL when no version qualifies. Runs as the caller, so row
-- level security applies.
CREATE OR REPLACE FUNCTION prism_current_version(p_tenant_id UUID, p_prism_id UUID)
RETURNS INTEGER
LANGUAGE sql
STABLE
SET search_path = public, pg_temp
AS $$
  SELECT max(version) FILTER (
    WHERE validation_status = 'ok'
       OR validation_status = 'unchecked'
       OR validation_status IS NULL
       OR (origin = 'person' AND (saved_by_person OR validation_status = 'unavailable'))
  )
  FROM prism_versions
  WHERE tenant_id = p_tenant_id AND prism_id = p_prism_id
$$;

REVOKE EXECUTE ON FUNCTION prism_current_version(UUID, UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION prism_current_version(UUID, UUID) TO rantai_app;

CREATE INDEX IF NOT EXISTS idx_prism_versions_check_queue
  ON prism_versions (validation_status, validation_checked_at, created_at)
  WHERE validation_status IN ('pending', 'checking');

-- The model that generated an answer, kept so a later save of its artifact can repair with the
-- same model. Nullable: rows written before this migration and API-inserted rows keep NULL.
ALTER TABLE chat_messages
  ADD COLUMN IF NOT EXISTS model TEXT;

COMMENT ON COLUMN chat_messages.model IS
  'The model that wrote an assistant answer, when known.';
