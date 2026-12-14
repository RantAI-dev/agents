-- Script language per Prism version: the entry file and its runtime, stored beside the body so a
-- later version inherits them instead of re-guessing from the manifest key. Nullable on purpose:
-- rows written before this migration keep NULL and stay on today's inference.

ALTER TABLE prism_versions
  ADD COLUMN IF NOT EXISTS entry_file TEXT,
  ADD COLUMN IF NOT EXISTS language TEXT;
