-- The row-locking cleanup query (FOR UPDATE SKIP LOCKED) also runs under the API role in existing
-- callers, so grant tenant-scoped UPDATE on staging rows as well (audit F11/F12).

GRANT UPDATE ON TABLE prism_motion_export_staging TO rantai_app;

DROP POLICY IF EXISTS prism_motion_export_staging_app_update ON prism_motion_export_staging;
CREATE POLICY prism_motion_export_staging_app_update ON prism_motion_export_staging
  FOR UPDATE TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
