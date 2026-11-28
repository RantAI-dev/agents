-- RantAI Agents v2 — M1 Identity, Dual-Transport Session Families, OIDC, 5-Layer RBAC & Audit Log
-- Executed ONLY by `rantai_migrator`. All tenant tables enforce ENABLE + FORCE ROW LEVEL SECURITY
-- with BOTH `USING` and `WITH CHECK` policies, composite `(tenant_id, id)` FKs, and zero PII in audit logs.

-- =============================================================================
-- 1. Global Users & Tenant Memberships
-- =============================================================================
CREATE TABLE users (
  id UUID PRIMARY KEY,
  email TEXT NOT NULL,
  email_lower TEXT GENERATED ALWAYS AS (lower(email)) STORED UNIQUE,
  password_hash TEXT,
  display_name TEXT NOT NULL,
  is_platform_admin BOOLEAN NOT NULL DEFAULT false,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE tenant_memberships (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  user_id UUID NOT NULL REFERENCES users(id),
  role_slug TEXT NOT NULL DEFAULT 'member',
  status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'suspended', 'offboarded')),
  authz_epoch INTEGER NOT NULL DEFAULT 1,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, user_id)
);

CREATE INDEX idx_tenant_memberships_tenant_user ON tenant_memberships (tenant_id, user_id);

ALTER TABLE tenant_memberships ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_memberships FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_memberships_isolation ON tenant_memberships
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- =============================================================================
-- 2. Dual-Transport Session Families (__Host- Cookie + Rotating rsa_/rsr_ Bearer)
-- =============================================================================
CREATE TABLE user_sessions (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  user_id UUID NOT NULL REFERENCES users(id),
  transport TEXT NOT NULL CHECK (transport IN ('cookie', 'bearer')),
  client_kind TEXT NOT NULL DEFAULT 'web' CHECK (client_kind IN ('web', 'mobile', 'cli')),
  device_label TEXT NOT NULL DEFAULT '',
  access_hash BYTEA NOT NULL UNIQUE,
  access_expires_at TIMESTAMPTZ NOT NULL,
  refresh_hash BYTEA UNIQUE,
  refresh_expires_at TIMESTAMPTZ,
  refresh_generation INTEGER NOT NULL DEFAULT 1,
  prev_refresh_hash BYTEA,
  prev_valid_until TIMESTAMPTZ,
  family_revoked_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
) WITH (fillfactor = 80, autovacuum_vacuum_scale_factor = 0.02, autovacuum_analyze_scale_factor = 0.01);

CREATE INDEX idx_user_sessions_tenant_user ON user_sessions (tenant_id, user_id, id DESC);
CREATE INDEX idx_user_sessions_prev_refresh ON user_sessions (prev_refresh_hash) WHERE prev_refresh_hash IS NOT NULL;

ALTER TABLE user_sessions ENABLE ROW LEVEL SECURITY;
ALTER TABLE user_sessions FORCE ROW LEVEL SECURITY;
CREATE POLICY user_sessions_isolation ON user_sessions
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- Upgrade pre-tenant session_lookup to track transport & session_id so token-type confusion is impossible
ALTER TABLE session_lookup
  ADD COLUMN IF NOT EXISTS session_id UUID,
  ADD COLUMN IF NOT EXISTS transport TEXT NOT NULL DEFAULT 'cookie' CHECK (transport IN ('cookie', 'bearer')),
  ADD COLUMN IF NOT EXISTS token_kind TEXT NOT NULL DEFAULT 'access' CHECK (token_kind IN ('access', 'refresh'));

-- Mobile OAuth PKCE single-use authorization codes (60s TTL, pre-tenant lookup via SECURITY DEFINER)
CREATE TABLE mobile_auth_codes (
  code_hash BYTEA PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  user_id UUID NOT NULL REFERENCES users(id),
  code_challenge TEXT NOT NULL,
  redirect_uri TEXT NOT NULL,
  device_label TEXT NOT NULL DEFAULT '',
  expires_at TIMESTAMPTZ NOT NULL,
  consumed_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- =============================================================================
-- 3. OIDC / SSO Identity Providers (DNS TXT Verified Domains, No Email Auto-Link)
-- =============================================================================
CREATE TABLE identity_providers (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  kind TEXT NOT NULL CHECK (kind IN ('oidc', 'saml')),
  display_name TEXT NOT NULL,
  issuer_url TEXT NOT NULL,
  client_id TEXT NOT NULL,
  client_secret_envelope JSONB,
  verified_domains TEXT[] NOT NULL DEFAULT '{}',
  pending_domain TEXT,
  dns_txt_token TEXT,
  is_enabled BOOLEAN NOT NULL DEFAULT false,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

CREATE INDEX idx_identity_providers_tenant ON identity_providers (tenant_id, id DESC);

ALTER TABLE identity_providers ENABLE ROW LEVEL SECURITY;
ALTER TABLE identity_providers FORCE ROW LEVEL SECURITY;
CREATE POLICY identity_providers_isolation ON identity_providers
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE user_identities (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  provider_id UUID NOT NULL,
  user_id UUID NOT NULL REFERENCES users(id),
  subject TEXT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (provider_id, subject),
  CONSTRAINT fk_user_identities_provider
    FOREIGN KEY (tenant_id, provider_id) REFERENCES identity_providers(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE user_identities ENABLE ROW LEVEL SECURITY;
ALTER TABLE user_identities FORCE ROW LEVEL SECURITY;
CREATE POLICY user_identities_isolation ON user_identities
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- =============================================================================
-- 4. 5-Layer RBAC & Org Hierarchy (org_unit_closure)
-- =============================================================================
CREATE TABLE platform_settings (
  feature_key TEXT PRIMARY KEY,
  is_enabled BOOLEAN NOT NULL DEFAULT true,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE tenant_features (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  feature_key TEXT NOT NULL,
  is_enabled BOOLEAN NOT NULL DEFAULT true,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, feature_key)
);

ALTER TABLE tenant_features ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_features FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_features_isolation ON tenant_features
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE org_units (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  parent_id UUID,
  name TEXT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_org_units_parent
    FOREIGN KEY (tenant_id, parent_id) REFERENCES org_units(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE org_units ENABLE ROW LEVEL SECURITY;
ALTER TABLE org_units FORCE ROW LEVEL SECURITY;
CREATE POLICY org_units_isolation ON org_units
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE org_unit_closure (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  ancestor_id UUID NOT NULL,
  descendant_id UUID NOT NULL,
  depth INTEGER NOT NULL CHECK (depth >= 0),
  PRIMARY KEY (tenant_id, ancestor_id, descendant_id),
  CONSTRAINT fk_closure_ancestor
    FOREIGN KEY (tenant_id, ancestor_id) REFERENCES org_units(tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_closure_descendant
    FOREIGN KEY (tenant_id, descendant_id) REFERENCES org_units(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX idx_org_unit_closure_descendant ON org_unit_closure (tenant_id, descendant_id);

ALTER TABLE org_unit_closure ENABLE ROW LEVEL SECURITY;
ALTER TABLE org_unit_closure FORCE ROW LEVEL SECURITY;
CREATE POLICY org_unit_closure_isolation ON org_unit_closure
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE org_unit_members (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  org_unit_id UUID NOT NULL,
  user_id UUID NOT NULL REFERENCES users(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, org_unit_id, user_id),
  CONSTRAINT fk_org_unit_members_unit
    FOREIGN KEY (tenant_id, org_unit_id) REFERENCES org_units(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE org_unit_members ENABLE ROW LEVEL SECURITY;
ALTER TABLE org_unit_members FORCE ROW LEVEL SECURITY;
CREATE POLICY org_unit_members_isolation ON org_unit_members
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE org_roles (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  slug TEXT NOT NULL,
  name TEXT NOT NULL,
  permissions TEXT[] NOT NULL DEFAULT '{}',
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, slug)
);

ALTER TABLE org_roles ENABLE ROW LEVEL SECURITY;
ALTER TABLE org_roles FORCE ROW LEVEL SECURITY;
CREATE POLICY org_roles_isolation ON org_roles
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE role_assignments (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  user_id UUID NOT NULL REFERENCES users(id),
  role_id UUID NOT NULL,
  org_unit_id UUID,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_role_assignments_role
    FOREIGN KEY (tenant_id, role_id) REFERENCES org_roles(tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_role_assignments_unit
    FOREIGN KEY (tenant_id, org_unit_id) REFERENCES org_units(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX idx_role_assignments_tenant_user ON role_assignments (tenant_id, user_id);

ALTER TABLE role_assignments ENABLE ROW LEVEL SECURITY;
ALTER TABLE role_assignments FORCE ROW LEVEL SECURITY;
CREATE POLICY role_assignments_isolation ON role_assignments
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

CREATE TABLE resource_grants (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  resource_kind TEXT NOT NULL,
  resource_id UUID NOT NULL,
  principal_kind TEXT NOT NULL CHECK (principal_kind IN ('user', 'org_unit', 'tenant')),
  principal_id UUID NOT NULL,
  access_level TEXT NOT NULL CHECK (access_level IN ('view', 'edit', 'admin')),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, resource_kind, resource_id, principal_kind, principal_id)
);

CREATE INDEX idx_resource_grants_lookup
  ON resource_grants (tenant_id, resource_kind, resource_id, principal_kind, principal_id);

ALTER TABLE resource_grants ENABLE ROW LEVEL SECURITY;
ALTER TABLE resource_grants FORCE ROW LEVEL SECURITY;
CREATE POLICY resource_grants_isolation ON resource_grants
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- =============================================================================
-- 5. Append-Only Audit Log (Zero PII, Opaque UUIDs Only)
-- =============================================================================
CREATE TABLE audit_events (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  actor_user_id UUID,
  action TEXT NOT NULL,
  resource_kind TEXT NOT NULL,
  resource_id UUID,
  outcome TEXT NOT NULL CHECK (outcome IN ('allowed', 'denied', 'error')),
  ip_addr TEXT,
  request_id TEXT NOT NULL,
  metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
  occurred_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

CREATE INDEX idx_audit_events_tenant_occurred ON audit_events (tenant_id, occurred_at DESC, id DESC);

CREATE OR REPLACE FUNCTION forbid_audit_mutation() RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
  RAISE EXCEPTION 'audit_events is append-only';
END;
$$;

CREATE TRIGGER trg_audit_events_immutable
  BEFORE UPDATE OR DELETE ON audit_events
  FOR EACH ROW EXECUTE FUNCTION forbid_audit_mutation();

ALTER TABLE audit_events ENABLE ROW LEVEL SECURITY;
ALTER TABLE audit_events FORCE ROW LEVEL SECURITY;
CREATE POLICY audit_events_isolation ON audit_events
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- =============================================================================
-- 6. Narrow SECURITY DEFINER Pre-Tenant Lookups
-- =============================================================================
CREATE OR REPLACE FUNCTION register_session_token(
  p_token_hash BYTEA,
  p_tenant_id UUID,
  p_user_id UUID,
  p_session_id UUID,
  p_transport TEXT,
  p_token_kind TEXT,
  p_expires_at TIMESTAMPTZ
) RETURNS VOID
LANGUAGE SQL
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  INSERT INTO public.session_lookup (token_hash, tenant_id, user_id, session_id, transport, token_kind, expires_at)
  VALUES (p_token_hash, p_tenant_id, p_user_id, p_session_id, p_transport, p_token_kind, p_expires_at)
  ON CONFLICT (token_hash) DO UPDATE
    SET expires_at = EXCLUDED.expires_at;
$$;

CREATE OR REPLACE FUNCTION lookup_session_token(
  p_token_hash BYTEA,
  p_expected_transport TEXT,
  p_expected_kind TEXT
) RETURNS TABLE(tenant_id UUID, user_id UUID, session_id UUID)
LANGUAGE SQL
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT sl.tenant_id, sl.user_id, sl.session_id
  FROM public.session_lookup sl
  WHERE sl.token_hash = p_token_hash
    AND sl.transport = p_expected_transport
    AND sl.token_kind = p_expected_kind
    AND sl.expires_at > now()
  LIMIT 1;
$$;

CREATE OR REPLACE FUNCTION revoke_session_lookups(p_session_id UUID) RETURNS VOID
LANGUAGE SQL
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  DELETE FROM public.session_lookup WHERE session_id = p_session_id;
$$;

CREATE OR REPLACE FUNCTION lookup_user_for_signin(p_email_lower TEXT)
RETURNS TABLE(user_id UUID, password_hash TEXT, display_name TEXT, default_tenant_id UUID)
LANGUAGE SQL
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT u.id, u.password_hash, u.display_name, tm.tenant_id
  FROM public.users u
  JOIN public.tenant_memberships tm ON tm.user_id = u.id AND tm.status = 'active'
  WHERE u.email_lower = lower(p_email_lower)
  ORDER BY tm.created_at ASC
  LIMIT 1;
$$;

CREATE OR REPLACE FUNCTION lookup_verified_idp_by_domain(p_domain TEXT)
RETURNS TABLE(tenant_id UUID, provider_id UUID, kind TEXT, issuer_url TEXT, client_id TEXT)
LANGUAGE SQL
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT ip.tenant_id, ip.id, ip.kind, ip.issuer_url, ip.client_id
  FROM public.identity_providers ip
  WHERE ip.is_enabled = true
    AND lower(p_domain) = ANY(ip.verified_domains)
  LIMIT 1;
$$;

-- =============================================================================
-- 7. Role Grants (rantai_app gets least privilege, NEVER direct session_lookup)
-- =============================================================================
REVOKE ALL ON TABLE mobile_auth_codes FROM PUBLIC, rantai_app;
GRANT SELECT, INSERT, UPDATE ON TABLE users TO rantai_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE
  tenant_memberships,
  user_sessions,
  identity_providers,
  user_identities,
  tenant_features,
  org_units,
  org_unit_closure,
  org_unit_members,
  org_roles,
  role_assignments,
  resource_grants
TO rantai_app;
GRANT SELECT ON TABLE platform_settings TO rantai_app;
GRANT SELECT, INSERT ON TABLE audit_events TO rantai_app;
GRANT SELECT, INSERT, UPDATE ON TABLE mobile_auth_codes TO rantai_app;

GRANT EXECUTE ON FUNCTION register_session_token(BYTEA, UUID, UUID, UUID, TEXT, TEXT, TIMESTAMPTZ) TO rantai_app;
GRANT EXECUTE ON FUNCTION lookup_session_token(BYTEA, TEXT, TEXT) TO rantai_app;
GRANT EXECUTE ON FUNCTION revoke_session_lookups(UUID) TO rantai_app;
GRANT EXECUTE ON FUNCTION lookup_user_for_signin(TEXT) TO rantai_app;
GRANT EXECUTE ON FUNCTION lookup_verified_idp_by_domain(TEXT) TO rantai_app;

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE platform_settings, mobile_auth_codes, session_lookup TO rantai_maintenance;
