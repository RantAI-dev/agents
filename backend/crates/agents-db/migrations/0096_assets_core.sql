-- Shared assets for Prisms (P0): durable asset records, normalized renditions, scope bindings
-- and per-turn selections. All tables use forced RLS with both USING and WITH CHECK, composite
-- tenant foreign keys and least-privilege maintenance grants.

CREATE TABLE assets (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  created_by_user_id UUID NOT NULL REFERENCES users(id),
  origin_kind TEXT NOT NULL CHECK (origin_kind IN ('chat', 'project', 'generated')),
  source_kind TEXT NOT NULL CHECK (source_kind IN ('chat_attachment', 'project_file', 'promotion')),
  source_id UUID NOT NULL,
  parent_asset_id UUID,
  source_sha256 TEXT NOT NULL,
  source_mime TEXT NOT NULL,
  source_byte_size BIGINT NOT NULL CHECK (source_byte_size >= 0),
  source_revision INTEGER NOT NULL DEFAULT 1 CHECK (source_revision > 0),
  label TEXT NOT NULL DEFAULT '',
  role TEXT NOT NULL DEFAULT 'other'
    CHECK (role IN ('logo', 'screenshot', 'photo', 'illustration', 'icon',
                    'background', 'reference', 'other')),
  status TEXT NOT NULL DEFAULT 'pending'
    CHECK (status IN ('pending', 'ready', 'failed', 'revoked')),
  failure_code TEXT,
  lease_until TIMESTAMPTZ,
  revoked_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_assets_parent
    FOREIGN KEY (tenant_id, parent_asset_id)
    REFERENCES assets (tenant_id, id) ON DELETE SET NULL (parent_asset_id),
  CONSTRAINT uq_assets_source
    UNIQUE (tenant_id, source_kind, source_id, source_revision)
);

CREATE INDEX idx_assets_tenant_created
  ON assets (tenant_id, created_at DESC, id DESC)
  WHERE revoked_at IS NULL;
CREATE INDEX idx_assets_source
  ON assets (tenant_id, source_kind, source_id);
CREATE INDEX idx_assets_parent
  ON assets (tenant_id, parent_asset_id)
  WHERE parent_asset_id IS NOT NULL;
CREATE INDEX idx_assets_outstanding_lease
  ON assets (tenant_id, lease_until)
  WHERE lease_until IS NOT NULL;
CREATE INDEX idx_assets_created_by
  ON assets (tenant_id, created_by_user_id, created_at DESC);

CREATE TABLE asset_renditions (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  asset_id UUID NOT NULL,
  variant TEXT NOT NULL CHECK (variant IN ('canonical', 'thumbnail')),
  normalization_revision INTEGER NOT NULL DEFAULT 1 CHECK (normalization_revision > 0),
  mime TEXT NOT NULL,
  width INTEGER NOT NULL CHECK (width > 0),
  height INTEGER NOT NULL CHECK (height > 0),
  byte_size BIGINT NOT NULL CHECK (byte_size >= 0),
  sha256 TEXT NOT NULL,
  object_key TEXT NOT NULL,
  revoked_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_asset_renditions_asset
    FOREIGN KEY (tenant_id, asset_id)
    REFERENCES assets (tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT uq_asset_renditions_source_variant
    UNIQUE (tenant_id, asset_id, variant, normalization_revision)
);

CREATE INDEX idx_asset_renditions_asset
  ON asset_renditions (tenant_id, asset_id);
CREATE INDEX idx_asset_renditions_sha
  ON asset_renditions (tenant_id, sha256);

CREATE TABLE asset_bindings (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  asset_id UUID NOT NULL,
  scope_kind TEXT NOT NULL CHECK (scope_kind IN ('chat_message', 'project')),
  chat_id UUID,
  message_id UUID,
  project_id UUID,
  allowed_use TEXT NOT NULL CHECK (allowed_use IN ('place', 'reference_only')),
  revoked_at TIMESTAMPTZ,
  created_by_user_id UUID NOT NULL REFERENCES users(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_asset_bindings_asset
    FOREIGN KEY (tenant_id, asset_id)
    REFERENCES assets (tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_asset_bindings_chat
    FOREIGN KEY (tenant_id, chat_id)
    REFERENCES chat_sessions (tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_asset_bindings_message
    FOREIGN KEY (tenant_id, message_id)
    REFERENCES chat_messages (tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_asset_bindings_project
    FOREIGN KEY (tenant_id, project_id)
    REFERENCES projects (tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT ck_asset_bindings_one_scope CHECK (
    (scope_kind = 'chat_message'
      AND chat_id IS NOT NULL
      AND message_id IS NOT NULL
      AND project_id IS NULL)
    OR
    (scope_kind = 'project'
      AND project_id IS NOT NULL
      AND chat_id IS NULL
      AND message_id IS NULL)
  )
);

CREATE OR REPLACE FUNCTION enforce_asset_binding_message() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
  IF NEW.scope_kind = 'chat_message' THEN
    IF NOT EXISTS (
      SELECT 1 FROM chat_messages m
      WHERE m.tenant_id = NEW.tenant_id
        AND m.id = NEW.message_id
        AND m.session_id = NEW.chat_id
        AND m.role = 'user'
    ) THEN
      RAISE EXCEPTION 'asset binding requires its exact chat user message';
    END IF;
    IF NOT EXISTS (
      SELECT 1 FROM chat_sessions s
      WHERE s.tenant_id = NEW.tenant_id
        AND s.id = NEW.chat_id
        AND s.user_id = NEW.created_by_user_id
        AND s.deleted_at IS NULL
    ) THEN
      RAISE EXCEPTION 'asset binding requires the live chat owner';
    END IF;
  END IF;
  RETURN NEW;
END;
$$;
REVOKE EXECUTE ON FUNCTION enforce_asset_binding_message() FROM PUBLIC;
DROP TRIGGER IF EXISTS trg_asset_bindings_message ON asset_bindings;
CREATE TRIGGER trg_asset_bindings_message
  BEFORE INSERT OR UPDATE OF asset_id, scope_kind, chat_id, message_id, project_id,
    created_by_user_id ON asset_bindings
  FOR EACH ROW EXECUTE FUNCTION enforce_asset_binding_message();

CREATE UNIQUE INDEX uq_asset_bindings_chat_message
  ON asset_bindings (tenant_id, asset_id, message_id)
  WHERE scope_kind = 'chat_message' AND revoked_at IS NULL;
CREATE UNIQUE INDEX uq_asset_bindings_project
  ON asset_bindings (tenant_id, asset_id, project_id)
  WHERE scope_kind = 'project' AND revoked_at IS NULL;
CREATE INDEX idx_asset_bindings_chat
  ON asset_bindings (tenant_id, chat_id, id DESC)
  WHERE scope_kind = 'chat_message' AND revoked_at IS NULL;
CREATE INDEX idx_asset_bindings_project
  ON asset_bindings (tenant_id, project_id, id DESC)
  WHERE scope_kind = 'project' AND revoked_at IS NULL;
CREATE INDEX idx_asset_bindings_asset
  ON asset_bindings (tenant_id, asset_id)
  WHERE revoked_at IS NULL;

CREATE TABLE turn_assets (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  chat_id UUID NOT NULL,
  run_id UUID NOT NULL,
  actor_user_id UUID NOT NULL REFERENCES users(id),
  message_id UUID,
  handle TEXT NOT NULL CHECK (handle ~ '^asset:a[1-9][0-9]{0,5}$'),
  asset_id UUID,
  asset_sha256 TEXT NOT NULL,
  asset_revision INTEGER NOT NULL DEFAULT 1 CHECK (asset_revision > 0),
  allowed_use TEXT NOT NULL CHECK (allowed_use IN ('place', 'reference_only')),
  audience TEXT NOT NULL DEFAULT 'chat' CHECK (audience IN ('chat', 'project')),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_turn_assets_chat
    FOREIGN KEY (tenant_id, chat_id)
    REFERENCES chat_sessions (tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_turn_assets_run
    FOREIGN KEY (tenant_id, chat_id, run_id)
    REFERENCES chat_runs (tenant_id, session_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_turn_assets_message
    FOREIGN KEY (tenant_id, message_id)
    REFERENCES chat_messages (tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_turn_assets_asset
    FOREIGN KEY (tenant_id, asset_id)
    REFERENCES assets (tenant_id, id) ON DELETE SET NULL (asset_id),
  CONSTRAINT uq_turn_assets_run_handle
    UNIQUE (tenant_id, run_id, handle)
);

CREATE INDEX idx_turn_assets_chat_handle
  ON turn_assets (tenant_id, chat_id, handle, id DESC);
CREATE INDEX idx_turn_assets_message
  ON turn_assets (tenant_id, message_id)
  WHERE message_id IS NOT NULL;
CREATE INDEX idx_turn_assets_asset
  ON turn_assets (tenant_id, asset_id)
  WHERE asset_id IS NOT NULL;

-- Forced RLS for all four tables.
ALTER TABLE assets ENABLE ROW LEVEL SECURITY;
ALTER TABLE assets FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS assets_isolation ON assets;
CREATE POLICY assets_isolation ON assets
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS assets_maintenance ON assets;
CREATE POLICY assets_maintenance ON assets
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS assets_definer ON assets;
CREATE POLICY assets_definer ON assets
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

ALTER TABLE asset_renditions ENABLE ROW LEVEL SECURITY;
ALTER TABLE asset_renditions FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS asset_renditions_isolation ON asset_renditions;
CREATE POLICY asset_renditions_isolation ON asset_renditions
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS asset_renditions_maintenance ON asset_renditions;
CREATE POLICY asset_renditions_maintenance ON asset_renditions
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS asset_renditions_definer ON asset_renditions;
CREATE POLICY asset_renditions_definer ON asset_renditions
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

ALTER TABLE asset_bindings ENABLE ROW LEVEL SECURITY;
ALTER TABLE asset_bindings FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS asset_bindings_isolation ON asset_bindings;
CREATE POLICY asset_bindings_isolation ON asset_bindings
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS asset_bindings_maintenance ON asset_bindings;
CREATE POLICY asset_bindings_maintenance ON asset_bindings
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS asset_bindings_definer ON asset_bindings;
CREATE POLICY asset_bindings_definer ON asset_bindings
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

ALTER TABLE turn_assets ENABLE ROW LEVEL SECURITY;
ALTER TABLE turn_assets FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS turn_assets_isolation ON turn_assets;
CREATE POLICY turn_assets_isolation ON turn_assets
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS turn_assets_maintenance ON turn_assets;
CREATE POLICY turn_assets_maintenance ON turn_assets
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());
DROP POLICY IF EXISTS turn_assets_definer ON turn_assets;
CREATE POLICY turn_assets_definer ON turn_assets
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- Application role: full DML on its tenant rows.
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE assets, asset_renditions, asset_bindings,
  turn_assets TO rantai_app;

-- Maintenance role: normalization and cleanup need only these columns/operations.
GRANT SELECT (tenant_id, id, source_kind, source_id, source_sha256, status, lease_until,
              revoked_at)
  ON TABLE assets TO rantai_maintenance;
GRANT UPDATE (status, failure_code, lease_until, revoked_at, updated_at)
  ON TABLE assets TO rantai_maintenance;
GRANT DELETE ON TABLE assets TO rantai_maintenance;

GRANT SELECT (tenant_id, asset_id, variant, normalization_revision, object_key, revoked_at)
  ON TABLE asset_renditions TO rantai_maintenance;
GRANT INSERT (id, tenant_id, asset_id, variant, normalization_revision, mime, width, height,
              byte_size, sha256, object_key)
  ON TABLE asset_renditions TO rantai_maintenance;
GRANT UPDATE (revoked_at, updated_at) ON TABLE asset_renditions TO rantai_maintenance;
GRANT DELETE ON TABLE asset_renditions TO rantai_maintenance;

GRANT SELECT (tenant_id, asset_id, revoked_at) ON TABLE asset_bindings TO rantai_maintenance;
GRANT UPDATE (revoked_at, updated_at) ON TABLE asset_bindings TO rantai_maintenance;
GRANT DELETE ON TABLE asset_bindings TO rantai_maintenance;

GRANT SELECT (tenant_id) ON TABLE turn_assets TO rantai_maintenance;
GRANT DELETE ON TABLE turn_assets TO rantai_maintenance;

-- Rendition objects follow the same durable deletion queue as other stored files.
DROP TRIGGER IF EXISTS trg_asset_renditions_object_deleted ON asset_renditions;
CREATE TRIGGER trg_asset_renditions_object_deleted
  AFTER DELETE ON asset_renditions
  FOR EACH ROW EXECUTE FUNCTION enqueue_object_deletion();
DROP TRIGGER IF EXISTS trg_asset_renditions_object_replaced ON asset_renditions;
CREATE TRIGGER trg_asset_renditions_object_replaced
  AFTER UPDATE OF object_key ON asset_renditions
  FOR EACH ROW WHEN (OLD.object_key IS DISTINCT FROM NEW.object_key)
  EXECUTE FUNCTION enqueue_object_deletion();

