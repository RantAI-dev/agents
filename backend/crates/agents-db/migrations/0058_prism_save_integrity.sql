-- Save integrity: a conflict the turn detected stays on the occurrence until a deliberate
-- overwrite replaces it, and artifacts synthetically closed between model steps are marked as
-- drafts so they are never saved as deliverables.

ALTER TABLE chat_prism_occurrences
  ADD COLUMN outcome TEXT NOT NULL DEFAULT 'saved'
    CHECK (outcome IN ('saved', 'conflict')),
  ADD COLUMN base_version INTEGER;

COMMENT ON COLUMN chat_prism_occurrences.outcome IS
  'saved when this occurrence stored a Prism version, conflict when a turn lost to a newer head.';
COMMENT ON COLUMN chat_prism_occurrences.base_version IS
  'The Prism head the answer was built on, when the server knew it.';

ALTER TABLE chat_messages
  ADD COLUMN prism_draft_ordinals INTEGER[] NOT NULL DEFAULT '{}';

COMMENT ON COLUMN chat_messages.prism_draft_ordinals IS
  'Zero-based ordinals of artifacts the tool loop closed synthetically between steps.';
