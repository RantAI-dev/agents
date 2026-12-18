-- Immutable per-version asset pins. A pin records the exact normalized rendition (or built-in
-- revision) a saved version uses. Mutable revocation state lives on assets/asset_renditions, so
-- pin rows are never updated; deleting the owning Prism version releases them.

CREATE TABLE prism_version_assets (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  version INTEGER NOT NULL CHECK (version > 0),
  handle TEXT NOT NULL CHECK (
    handle ~ '^asset:a[1-9][0-9]{0,5}$' OR handle LIKE 'icon:lucide/%'
  ),
  asset_id UUID,
  rendition_id UUID,
  built_in_revision TEXT,
  digest TEXT NOT NULL,
  mime TEXT NOT NULL,
  width INTEGER NOT NULL CHECK (width > 0),
  height INTEGER NOT NULL CHECK (height > 0),
  byte_size BIGINT NOT NULL CHECK (byte_size >= 0),
  allowed_use TEXT NOT NULL CHECK (allowed_use IN ('place', 'reference_only')),
  placement JSONB NOT NULL DEFAULT '{}'::jsonb,
  authorizing_user_id UUID NOT NULL REFERENCES users(id),
  provenance JSONB NOT NULL DEFAULT '{}'::jsonb,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_prism_version_assets_version
    FOREIGN KEY (tenant_id, prism_id, version)
    REFERENCES prism_versions (tenant_id, prism_id, version) ON DELETE CASCADE,
  CONSTRAINT fk_prism_version_assets_asset
    FOREIGN KEY (tenant_id, asset_id)
    REFERENCES assets (tenant_id, id) ON DELETE RESTRICT,
  CONSTRAINT fk_prism_version_assets_rendition
    FOREIGN KEY (tenant_id, rendition_id)
    REFERENCES asset_renditions (tenant_id, id) ON DELETE RESTRICT,
  CONSTRAINT ck_prism_version_assets_target CHECK (
    (asset_id IS NOT NULL AND rendition_id IS NOT NULL AND built_in_revision IS NULL)
    OR (asset_id IS NULL AND rendition_id IS NULL AND built_in_revision IS NOT NULL)
  ),
  CONSTRAINT uq_prism_version_assets_handle
    UNIQUE (tenant_id, prism_id, version, handle)
);

CREATE INDEX idx_prism_version_assets_version
  ON prism_version_assets (tenant_id, prism_id, version, handle);
CREATE INDEX idx_prism_version_assets_asset
  ON prism_version_assets (tenant_id, asset_id)
  WHERE asset_id IS NOT NULL;
CREATE INDEX idx_prism_version_assets_rendition
  ON prism_version_assets (tenant_id, rendition_id)
  WHERE rendition_id IS NOT NULL;
CREATE INDEX idx_prism_version_assets_digest
  ON prism_version_assets (tenant_id, digest);

ALTER TABLE prism_version_assets ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_version_assets FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS prism_version_assets_isolation ON prism_version_assets;
CREATE POLICY prism_version_assets_isolation ON prism_version_assets
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS prism_version_assets_maintenance ON prism_version_assets;
CREATE POLICY prism_version_assets_maintenance ON prism_version_assets
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS prism_version_assets_definer ON prism_version_assets;
CREATE POLICY prism_version_assets_definer ON prism_version_assets
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, DELETE ON TABLE prism_version_assets TO rantai_app;
GRANT SELECT (tenant_id, asset_id) ON TABLE prism_version_assets TO rantai_maintenance;
GRANT DELETE ON TABLE prism_version_assets TO rantai_maintenance;

-- Pin rows are immutable. Revocation is recorded on the asset/rendition grant; a pin is only
-- removed when its Prism version is deleted (cascade) or during an explicit erasure.
CREATE OR REPLACE FUNCTION forbid_prism_version_asset_update() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
  RAISE EXCEPTION 'prism_version_assets pins are immutable';
END;
$$;
REVOKE EXECUTE ON FUNCTION forbid_prism_version_asset_update() FROM PUBLIC;

DROP TRIGGER IF EXISTS trg_prism_version_assets_immutable ON prism_version_assets;
CREATE TRIGGER trg_prism_version_assets_immutable
  BEFORE UPDATE ON prism_version_assets
  FOR EACH ROW EXECUTE FUNCTION forbid_prism_version_asset_update();
