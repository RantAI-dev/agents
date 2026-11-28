-- RantAI Agents v2 — M0 Airtight PostgreSQL 18 RLS & Tenancy Foundation
-- Executed ONLY by `rantai_migrator`. Runtime queries use `rantai_app` (NOSUPERUSER NOBYPASSRLS).

CREATE OR REPLACE FUNCTION app_tenant_id() RETURNS UUID
LANGUAGE SQL STABLE
AS $$
  SELECT NULLIF(current_setting('app.tenant_id', true), '')::uuid;
$$;

CREATE OR REPLACE FUNCTION app_user_id() RETURNS UUID
LANGUAGE SQL STABLE
AS $$
  SELECT NULLIF(current_setting('app.user_id', true), '')::uuid;
$$;

GRANT EXECUTE ON FUNCTION app_tenant_id() TO rantai_app, rantai_maintenance;
GRANT EXECUTE ON FUNCTION app_user_id() TO rantai_app, rantai_maintenance;

-- Global tenant directory (pre-tenant lookup controlled via SECURITY DEFINER helpers)
CREATE TABLE tenants (
  id UUID PRIMARY KEY,
  slug TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  home_cell_id TEXT NOT NULL DEFAULT 'cell-local',
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Tenant-scoped parent table demonstrating composite (tenant_id, id) PK/FK + FORCE RLS
CREATE TABLE rls_smoke_parents (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  label TEXT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

CREATE TABLE rls_smoke_items (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  parent_id UUID NOT NULL,
  payload TEXT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  CONSTRAINT fk_rls_smoke_items_parent
    FOREIGN KEY (tenant_id, parent_id) REFERENCES rls_smoke_parents(tenant_id, id)
);

CREATE INDEX idx_rls_smoke_items_tenant_id ON rls_smoke_items (tenant_id, id DESC);

ALTER TABLE rls_smoke_parents ENABLE ROW LEVEL SECURITY;
ALTER TABLE rls_smoke_parents FORCE ROW LEVEL SECURITY;
CREATE POLICY rls_smoke_parents_isolation ON rls_smoke_parents
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

ALTER TABLE rls_smoke_items ENABLE ROW LEVEL SECURITY;
ALTER TABLE rls_smoke_items FORCE ROW LEVEL SECURITY;
CREATE POLICY rls_smoke_items_isolation ON rls_smoke_items
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- Global pre-tenant lookup table (NO direct SELECT granted to rantai_app; read ONLY via SECURITY DEFINER)
CREATE TABLE session_lookup (
  token_hash BYTEA PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  user_id UUID NOT NULL,
  expires_at TIMESTAMPTZ NOT NULL
);

CREATE OR REPLACE FUNCTION lookup_session_tenant(p_token_hash BYTEA)
RETURNS TABLE(tenant_id UUID, user_id UUID)
LANGUAGE SQL
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT sl.tenant_id, sl.user_id
  FROM public.session_lookup sl
  WHERE sl.token_hash = p_token_hash
    AND sl.expires_at > now()
  LIMIT 1;
$$;

REVOKE ALL ON TABLE session_lookup FROM PUBLIC, rantai_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE tenants TO rantai_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE rls_smoke_parents, rls_smoke_items TO rantai_app;
GRANT EXECUTE ON FUNCTION lookup_session_tenant(BYTEA) TO rantai_app;
GRANT SELECT, DELETE ON TABLE session_lookup TO rantai_maintenance;
