-- Background Motion artifact and placement recovery runs as rantai_maintenance under tenant-scoped
-- RLS. Add the reads and inserts that recovery needs without granting delete on shared Prism rows.

GRANT SELECT ON TABLE prisms, prism_versions TO rantai_maintenance;
GRANT INSERT ON TABLE prism_motion_artifacts, prism_motion_stills, prism_comment_placements
  TO rantai_maintenance;
GRANT SELECT (tenant_id, id, object_key, mime_type, byte_size) ON TABLE chat_attachments
  TO rantai_maintenance;
GRANT SELECT (tenant_id, id, object_key, content_type, size_bytes) ON TABLE project_files
  TO rantai_maintenance;
