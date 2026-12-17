-- Motion version lineage: one explicit durable record per version transition (§5, F10).
-- Rows are nullable for non-Motion kinds and historical versions; mapping treats a missing record
-- as uncertain (needs_review) and never infers timing from scene durations.

ALTER TABLE prism_versions
  ADD COLUMN IF NOT EXISTS lineage_json JSONB;

COMMENT ON COLUMN prism_versions.lineage_json IS
  'Motion transition lineage from version-1 to version: per-shot frame maps, declared setShotDuration retimes and deleted-shot tombstones.';
