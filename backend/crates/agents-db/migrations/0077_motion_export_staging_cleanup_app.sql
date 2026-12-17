-- Tenant-scoped app read/delete on staging rows so maintenance cleanup helpers also run under
-- the API role in existing callers; writes remain maintenance-only (audit F11/F12).

GRANT SELECT, DELETE ON TABLE prism_motion_export_staging TO rantai_app;

DROP POLICY IF EXISTS prism_motion_export_staging_app_select ON prism_motion_export_staging;
CREATE POLICY prism_motion_export_staging_app_select ON prism_motion_export_staging
  FOR SELECT TO rantai_app
  USING (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_export_staging_app_delete ON prism_motion_export_staging;
CREATE POLICY prism_motion_export_staging_app_delete ON prism_motion_export_staging
  FOR DELETE TO rantai_app
  USING (tenant_id = app_tenant_id());
