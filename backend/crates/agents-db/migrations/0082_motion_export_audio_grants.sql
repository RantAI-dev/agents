-- Motion export hardening: freeze the authorizing actor and source of an optional audio bed so
-- export admission, worker load, publication and cached delivery revalidate live file rights
-- instead of trusting only a stored object key (re-audit N02).

ALTER TABLE prism_motion_exports
  ADD COLUMN IF NOT EXISTS audio_file_id UUID,
  ADD COLUMN IF NOT EXISTS audio_source_kind TEXT,
  ADD COLUMN IF NOT EXISTS audio_authorized_user_id UUID REFERENCES users(id);

ALTER TABLE prism_motion_exports
  DROP CONSTRAINT IF EXISTS ck_prism_motion_exports_audio_source_kind;
ALTER TABLE prism_motion_exports
  ADD CONSTRAINT ck_prism_motion_exports_audio_source_kind
  CHECK (audio_source_kind IS NULL OR audio_source_kind IN ('chat_attachment', 'project_file'));

-- Legacy rows with an audio config keep NULL identity columns so the additive migration succeeds;
-- runtime checks refuse them explicitly until a new export records a verifiable grant.
ALTER TABLE prism_motion_exports
  DROP CONSTRAINT IF EXISTS ck_prism_motion_exports_audio_identity;
ALTER TABLE prism_motion_exports
  ADD CONSTRAINT ck_prism_motion_exports_audio_identity
  CHECK (
    (audio_file_id IS NULL AND audio_source_kind IS NULL AND audio_authorized_user_id IS NULL)
    OR (
      audio_config <> 'none'
      AND audio_file_id IS NOT NULL
      AND audio_source_kind IS NOT NULL
      AND audio_authorized_user_id IS NOT NULL
    )
  );
