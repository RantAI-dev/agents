-- Per-version build check: every column stays nullable so rows written before this migration
-- read as `unchecked` and keep opening exactly as they did.

ALTER TABLE prism_versions
  ADD COLUMN IF NOT EXISTS validation_status TEXT,
  ADD COLUMN IF NOT EXISTS validation_diagnostics TEXT,
  ADD COLUMN IF NOT EXISTS validation_checked_at TIMESTAMPTZ,
  ADD COLUMN IF NOT EXISTS repair_status TEXT;

-- The version share links, the gallery and exports show: the newest version that is not
-- invalid, or the newest overall when every version is invalid. `latest_version` keeps
-- naming the head (the highest number, optimistic locks included) either way.
ALTER TABLE prisms
  ADD COLUMN IF NOT EXISTS current_version INTEGER;

-- One automatic repair per saved answer occurrence, claimed atomically so two racing
-- requests cannot both repair it. Interim `repairing` is replaced by the outcome.
ALTER TABLE chat_prism_occurrences
  ADD COLUMN IF NOT EXISTS repair_status TEXT,
  ADD COLUMN IF NOT EXISTS repair_claimed_at TIMESTAMPTZ;
