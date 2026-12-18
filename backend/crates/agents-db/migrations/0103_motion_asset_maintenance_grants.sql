-- Background Motion sweeps and exports use the maintenance role to read shared-asset metadata,
-- turn handle mappings and to pin exact renditions into prism_version_assets.

GRANT SELECT (label) ON TABLE assets TO rantai_maintenance;

GRANT SELECT (id, sha256, mime, width, height, byte_size)
  ON TABLE asset_renditions TO rantai_maintenance;

GRANT SELECT (scope_kind, chat_id, project_id, allowed_use)
  ON TABLE asset_bindings TO rantai_maintenance;

GRANT SELECT (id, run_id, handle, asset_id, actor_user_id, chat_id, message_id, allowed_use,
              created_at)
  ON TABLE turn_assets TO rantai_maintenance;

GRANT INSERT ON TABLE prism_version_assets TO rantai_maintenance;
GRANT SELECT (tenant_id, prism_id, version, handle)
  ON TABLE prism_version_assets TO rantai_maintenance;
