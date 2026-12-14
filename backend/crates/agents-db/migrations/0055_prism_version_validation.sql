-- Per-version build check: every column stays nullable so rows written before this migration
-- read as `unchecked` and keep opening exactly as they did.

ALTER TABLE prism_versions
  ADD COLUMN IF NOT EXISTS validation_status TEXT,
  ADD COLUMN IF NOT EXISTS validation_diagnostics TEXT,
  ADD COLUMN IF NOT EXISTS validation_checked_at TIMESTAMPTZ,
  ADD COLUMN IF NOT EXISTS repair_status TEXT,
  -- A version a person saved themselves is shown even when its check fails.
  ADD COLUMN IF NOT EXISTS saved_by_person BOOLEAN NOT NULL DEFAULT false;

-- The version share links, the gallery and exports show: the newest that is not invalid, or the
-- newest overall when every version is. Computed, not stored: a stored copy goes stale when two
-- checks finish out of order. Runs as the caller, so row level security applies.
CREATE OR REPLACE FUNCTION prism_current_version(p_tenant_id UUID, p_prism_id UUID)
RETURNS INTEGER
LANGUAGE sql
STABLE
SET search_path = public, pg_temp
AS $$
  SELECT COALESCE(
    max(version) FILTER (WHERE saved_by_person OR validation_status IS DISTINCT FROM 'invalid'),
    max(version)
  )
  FROM prism_versions
  WHERE tenant_id = p_tenant_id AND prism_id = p_prism_id
$$;

REVOKE EXECUTE ON FUNCTION prism_current_version(UUID, UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION prism_current_version(UUID, UUID) TO rantai_app;

-- One automatic repair per saved answer occurrence, claimed atomically so two racing
-- requests cannot both repair it. Interim `repairing` is replaced by the outcome.
ALTER TABLE chat_prism_occurrences
  ADD COLUMN IF NOT EXISTS repair_status TEXT,
  ADD COLUMN IF NOT EXISTS repair_claimed_at TIMESTAMPTZ;

-- The repair call is paid for, so its usage is told apart from the chat turn's.
ALTER TABLE usage_events DROP CONSTRAINT IF EXISTS usage_events_purpose_check;
ALTER TABLE usage_events ADD CONSTRAINT usage_events_purpose_check
  CHECK (purpose IN ('chat', 'decision', 'guard', 'memory', 'draft', 'eval', 'agent_test', 'prism_repair'));
