-- RantAI Agents v2 — SOTA Prism Layer (Wave 1 + Wave 2):
-- 1. Pinned resolved Design System snapshot per immutable prism_version
-- 2. Public share link resolver v2 returning design_snapshot_json
-- 3. Durable server-side Chat <-> Prism artifact bindings & occurrences (FORCE RLS)
-- 4. Server-side Prism library search & recency indexes

-- =============================================================================
-- 1. Immutable Design System Snapshot per Prism Version
-- =============================================================================
ALTER TABLE prism_versions
  ADD COLUMN IF NOT EXISTS design_snapshot_json JSONB;

-- =============================================================================
-- 2. Public Share Link Resolver v2 (returns pinned design_snapshot_json)
-- =============================================================================
CREATE OR REPLACE FUNCTION resolve_prism_public_link_v2(p_token_hash BYTEA)
RETURNS TABLE(
  prism_id UUID,
  title TEXT,
  kind TEXT,
  version INTEGER,
  body_content TEXT,
  design_snapshot_json JSONB
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_link RECORD;
BEGIN
  SELECT l.tenant_id, l.prism_id, l.version
    INTO v_link
  FROM public.prism_public_links l
  WHERE l.token_hash = p_token_hash
    AND l.revoked_at IS NULL
    AND (l.expires_at IS NULL OR l.expires_at > now())
  LIMIT 1;

  IF NOT FOUND THEN
    RETURN;
  END IF;

  -- Transaction-local tenant context so FORCE RLS scopes strictly to v_link.tenant_id.
  PERFORM set_config('app.tenant_id', v_link.tenant_id::text, true);

  RETURN QUERY
  SELECT
    p.id,
    p.title,
    p.kind,
    v_link.version,
    pv.body_content,
    pv.design_snapshot_json
  FROM public.prisms p
  JOIN public.prism_versions pv
    ON pv.tenant_id = p.tenant_id AND pv.prism_id = p.id AND pv.version = v_link.version
  WHERE p.tenant_id = v_link.tenant_id
    AND p.id = v_link.prism_id
    AND p.deleted_at IS NULL
  LIMIT 1;
END;
$$;

GRANT EXECUTE ON FUNCTION resolve_prism_public_link_v2(BYTEA) TO rantai_app;

-- =============================================================================
-- 3. Durable Chat <-> Prism Artifact Bindings & Occurrences (FORCE RLS)
-- =============================================================================
CREATE TABLE IF NOT EXISTS chat_prism_bindings (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  chat_id UUID NOT NULL,
  slug TEXT NOT NULL,
  prism_id UUID NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('html', 'react', 'markdown', 'mermaid', 'svg', 'deck', 'code')),
  latest_version INTEGER NOT NULL DEFAULT 1 CHECK (latest_version > 0),
  latest_sha256 TEXT NOT NULL DEFAULT '',
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, chat_id, slug),
  CONSTRAINT fk_chat_prism_bindings_chat
    FOREIGN KEY (tenant_id, chat_id) REFERENCES chat_sessions(tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_chat_prism_bindings_prism
    FOREIGN KEY (tenant_id, prism_id) REFERENCES prisms(tenant_id, id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS chat_prism_occurrences (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  chat_id UUID NOT NULL,
  message_id TEXT NOT NULL,
  ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
  slug TEXT NOT NULL,
  prism_id UUID NOT NULL,
  version INTEGER NOT NULL CHECK (version > 0),
  content_sha256 TEXT NOT NULL DEFAULT '',
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, chat_id, message_id, ordinal),
  CONSTRAINT fk_chat_prism_occ_chat
    FOREIGN KEY (tenant_id, chat_id) REFERENCES chat_sessions(tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_chat_prism_occ_prism
    FOREIGN KEY (tenant_id, prism_id) REFERENCES prisms(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_chat_prism_bindings_chat
  ON chat_prism_bindings (tenant_id, chat_id, updated_at DESC);

CREATE INDEX IF NOT EXISTS idx_chat_prism_occurrences_chat
  ON chat_prism_occurrences (tenant_id, chat_id, created_at ASC);

ALTER TABLE chat_prism_bindings ENABLE ROW LEVEL SECURITY;
ALTER TABLE chat_prism_bindings FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS chat_prism_bindings_isolation ON chat_prism_bindings;
CREATE POLICY chat_prism_bindings_isolation ON chat_prism_bindings
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS chat_prism_bindings_maintenance ON chat_prism_bindings;
CREATE POLICY chat_prism_bindings_maintenance ON chat_prism_bindings
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

ALTER TABLE chat_prism_occurrences ENABLE ROW LEVEL SECURITY;
ALTER TABLE chat_prism_occurrences FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS chat_prism_occurrences_isolation ON chat_prism_occurrences;
CREATE POLICY chat_prism_occurrences_isolation ON chat_prism_occurrences
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS chat_prism_occurrences_maintenance ON chat_prism_occurrences;
CREATE POLICY chat_prism_occurrences_maintenance ON chat_prism_occurrences
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE chat_prism_bindings TO rantai_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE chat_prism_occurrences TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE chat_prism_bindings TO rantai_maintenance;
GRANT SELECT, UPDATE, DELETE ON TABLE chat_prism_occurrences TO rantai_maintenance;

-- =============================================================================
-- 4. Server-side Prism Search & Recency Indexes
-- =============================================================================
CREATE INDEX IF NOT EXISTS idx_prisms_tenant_updated
  ON prisms (tenant_id, updated_at DESC, id DESC)
  WHERE deleted_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_prisms_tenant_title_tsv
  ON prisms USING GIN (to_tsvector('simple', title))
  WHERE deleted_at IS NULL;
