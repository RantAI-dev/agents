-- Motion adapter for shared assets (spec §5): scene assets may be backed by the shared asset
-- service, including deterministic catalog stills. Grants pin the exact rendition they authorized.
-- Catalog stills are tenant-local records with no user upload behind them.

ALTER TABLE assets DROP CONSTRAINT IF EXISTS assets_source_kind_check;
ALTER TABLE assets ADD CONSTRAINT assets_source_kind_check
  CHECK (source_kind IN ('chat_attachment', 'project_file', 'promotion', 'generated',
                         'catalog_icon'));

ALTER TABLE prism_motion_version_files
  ADD COLUMN IF NOT EXISTS rendition_id UUID;

ALTER TABLE prism_motion_version_files
  DROP CONSTRAINT IF EXISTS prism_motion_version_files_source_kind_check;
ALTER TABLE prism_motion_version_files
  ADD CONSTRAINT prism_motion_version_files_source_kind_check
  CHECK (source_kind IN ('chat_attachment', 'project_file', 'asset'));

ALTER TABLE prism_motion_version_files
  DROP CONSTRAINT IF EXISTS ck_prism_motion_version_files_rendition;
ALTER TABLE prism_motion_version_files
  ADD CONSTRAINT ck_prism_motion_version_files_rendition
  CHECK ((source_kind = 'asset') = (rendition_id IS NOT NULL));

ALTER TABLE prism_motion_version_files
  DROP CONSTRAINT IF EXISTS fk_prism_motion_version_files_rendition;
ALTER TABLE prism_motion_version_files
  ADD CONSTRAINT fk_prism_motion_version_files_rendition
  FOREIGN KEY (tenant_id, rendition_id)
  REFERENCES asset_renditions (tenant_id, id) ON DELETE RESTRICT;

CREATE INDEX IF NOT EXISTS idx_prism_motion_version_files_rendition
  ON prism_motion_version_files (tenant_id, rendition_id)
  WHERE rendition_id IS NOT NULL;
