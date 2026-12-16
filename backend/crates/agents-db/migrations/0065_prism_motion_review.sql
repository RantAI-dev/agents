-- Motion review: motion comment anchors, thread revisions, version placements, and generic
-- idempotency records. Every new table uses composite tenant/Prism/version keys and FORCE RLS.

ALTER TABLE prism_comments DROP CONSTRAINT IF EXISTS prism_comments_anchor_kind_check;
ALTER TABLE prism_comments ADD CONSTRAINT prism_comments_anchor_kind_check
  CHECK (anchor_kind IN ('element', 'text', 'code_line', 'general', 'motion'));

ALTER TABLE prism_comments
  ADD COLUMN IF NOT EXISTS revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0);

ALTER TABLE prism_comments DROP CONSTRAINT IF EXISTS prism_comments_scope_unique;
ALTER TABLE prism_comments ADD CONSTRAINT prism_comments_scope_unique
  UNIQUE (tenant_id, prism_id, id);

CREATE TABLE IF NOT EXISTS prism_comment_placements (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  root_id UUID NOT NULL,
  version INTEGER NOT NULL CHECK (version > 0),
  anchor_json JSONB NOT NULL,
  mapping_state TEXT NOT NULL
    CHECK (mapping_state IN ('exact', 'mapped', 'needs_review', 'manually_pinned')),
  placement_revision INTEGER NOT NULL DEFAULT 1 CHECK (placement_revision > 0),
  provenance_json JSONB NOT NULL DEFAULT '{}'::jsonb,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, prism_id, root_id, version),
  CONSTRAINT fk_prism_comment_placements_root
    FOREIGN KEY (tenant_id, prism_id, root_id)
    REFERENCES prism_comments (tenant_id, prism_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_prism_comment_placements_version
    FOREIGN KEY (tenant_id, prism_id, version)
    REFERENCES prism_versions (tenant_id, prism_id, version) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_prism_comment_placements_root
  ON prism_comment_placements (tenant_id, prism_id, root_id);

ALTER TABLE prism_comment_placements ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_comment_placements FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_comment_placements_isolation ON prism_comment_placements;
CREATE POLICY prism_comment_placements_isolation ON prism_comment_placements
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_comment_placements_maintenance ON prism_comment_placements;
CREATE POLICY prism_comment_placements_maintenance ON prism_comment_placements
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_comment_placements_definer ON prism_comment_placements;
CREATE POLICY prism_comment_placements_definer ON prism_comment_placements
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_comment_placements TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE prism_comment_placements TO rantai_maintenance;

CREATE TABLE IF NOT EXISTS idempotency_records (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  actor TEXT NOT NULL,
  action TEXT NOT NULL,
  resource TEXT NOT NULL,
  idempotency_key TEXT NOT NULL,
  request_sha256 BYTEA NOT NULL,
  response_status INTEGER NOT NULL CHECK (response_status BETWEEN 100 AND 599),
  response_body JSONB NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, actor, action, resource, idempotency_key)
);

ALTER TABLE idempotency_records ENABLE ROW LEVEL SECURITY;
ALTER TABLE idempotency_records FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS idempotency_records_isolation ON idempotency_records;
CREATE POLICY idempotency_records_isolation ON idempotency_records
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS idempotency_records_maintenance ON idempotency_records;
CREATE POLICY idempotency_records_maintenance ON idempotency_records
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS idempotency_records_definer ON idempotency_records;
CREATE POLICY idempotency_records_definer ON idempotency_records
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT ON TABLE idempotency_records TO rantai_app;
GRANT SELECT, DELETE ON TABLE idempotency_records TO rantai_maintenance;

-- Maps an active invite token to its tenant only, so the caller can open a tenant-scoped
-- transaction and re-read the invite under RLS before every read or write.
CREATE OR REPLACE FUNCTION resolve_prism_invite_tenant(p_token_hash BYTEA)
RETURNS UUID
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT i.tenant_id
  FROM public.prism_email_invites i
  WHERE i.token_hash = p_token_hash
    AND i.status = 'pending'
    AND i.expires_at > now()
  LIMIT 1
$$;

REVOKE EXECUTE ON FUNCTION resolve_prism_invite_tenant(BYTEA) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION resolve_prism_invite_tenant(BYTEA) TO rantai_app;
