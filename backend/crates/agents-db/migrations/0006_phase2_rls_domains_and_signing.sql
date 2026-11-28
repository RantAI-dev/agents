-- RantAI Agents v2 — Phase 2 Security Hardening (Opus Audit MEDIUM M1, M2, M3)
-- Executed ONLY by `rantai_migrator`. Zero BYPASSRLS required (managed-PG safe).

-- =============================================================================
-- 1. Pre-tenant Sign-In Membership Projection (fixes lookup_user_for_signin under FORCE RLS)
-- =============================================================================
CREATE TABLE auth_membership_lookup (
  user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  status TEXT NOT NULL CHECK (status IN ('active', 'suspended', 'offboarded')),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (user_id, tenant_id)
);

CREATE INDEX idx_auth_membership_lookup_user_active
  ON auth_membership_lookup (user_id, created_at ASC)
  WHERE status = 'active';

REVOKE ALL ON TABLE auth_membership_lookup FROM PUBLIC, rantai_app;
GRANT SELECT, DELETE ON TABLE auth_membership_lookup TO rantai_maintenance;

CREATE OR REPLACE FUNCTION sync_auth_membership_lookup() RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    DELETE FROM public.auth_membership_lookup
    WHERE user_id = OLD.user_id AND tenant_id = OLD.tenant_id;
    RETURN OLD;
  END IF;

  INSERT INTO public.auth_membership_lookup (user_id, tenant_id, status, created_at)
  VALUES (NEW.user_id, NEW.tenant_id, NEW.status, NEW.created_at)
  ON CONFLICT (user_id, tenant_id)
  DO UPDATE SET status = EXCLUDED.status;
  RETURN NEW;
END;
$$;

REVOKE EXECUTE ON FUNCTION sync_auth_membership_lookup() FROM PUBLIC;

CREATE TRIGGER trg_sync_auth_membership_lookup
  AFTER INSERT OR UPDATE OR DELETE ON tenant_memberships
  FOR EACH ROW EXECUTE FUNCTION sync_auth_membership_lookup();

-- Backfill existing rows cleanly (migrations run on a clean or existing DB).
INSERT INTO auth_membership_lookup (user_id, tenant_id, status, created_at)
SELECT user_id, tenant_id, status, created_at
FROM tenant_memberships
ON CONFLICT (user_id, tenant_id)
DO UPDATE SET status = EXCLUDED.status;

CREATE OR REPLACE FUNCTION lookup_user_for_signin(p_email_lower TEXT)
RETURNS TABLE(user_id UUID, password_hash TEXT, display_name TEXT, default_tenant_id UUID)
LANGUAGE SQL
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT u.id, u.password_hash, u.display_name, m.tenant_id
  FROM public.users u
  JOIN public.auth_membership_lookup m
    ON m.user_id = u.id AND m.status = 'active'
  WHERE u.email_lower = lower(p_email_lower)
  ORDER BY m.created_at ASC
  LIMIT 1;
$$;

REVOKE EXECUTE ON FUNCTION lookup_user_for_signin(TEXT) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION lookup_user_for_signin(TEXT) TO rantai_app;

-- =============================================================================
-- 2. Global Unique Verified SSO Domains (fixes M2 cross-tenant domain takeover + M1 FORCE RLS)
-- =============================================================================
CREATE TABLE verified_domains (
  domain TEXT PRIMARY KEY CHECK (domain = lower(domain) AND length(domain) >= 3),
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  provider_id UUID NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('oidc', 'saml')),
  issuer_url TEXT NOT NULL,
  client_id TEXT NOT NULL,
  is_enabled BOOLEAN NOT NULL DEFAULT true,
  verified_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  CONSTRAINT fk_verified_domains_idp
    FOREIGN KEY (tenant_id, provider_id) REFERENCES identity_providers(tenant_id, id) ON DELETE CASCADE
);

REVOKE ALL ON TABLE verified_domains FROM PUBLIC, rantai_app;
GRANT SELECT, DELETE ON TABLE verified_domains TO rantai_maintenance;

CREATE OR REPLACE FUNCTION sync_verified_domains() RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    DELETE FROM public.verified_domains
    WHERE tenant_id = OLD.tenant_id AND provider_id = OLD.id;
    RETURN OLD;
  END IF;

  DELETE FROM public.verified_domains
  WHERE tenant_id = NEW.tenant_id AND provider_id = NEW.id;

  IF NEW.verified_domains IS NOT NULL AND array_length(NEW.verified_domains, 1) > 0 THEN
    INSERT INTO public.verified_domains
      (domain, tenant_id, provider_id, kind, issuer_url, client_id, is_enabled)
    SELECT DISTINCT lower(trim(d)), NEW.tenant_id, NEW.id, NEW.kind, NEW.issuer_url, NEW.client_id, NEW.is_enabled
    FROM unnest(NEW.verified_domains) AS d
    WHERE length(trim(d)) >= 3;
  END IF;

  RETURN NEW;
END;
$$;

REVOKE EXECUTE ON FUNCTION sync_verified_domains() FROM PUBLIC;

CREATE TRIGGER trg_sync_verified_domains
  AFTER INSERT OR UPDATE OR DELETE ON identity_providers
  FOR EACH ROW EXECUTE FUNCTION sync_verified_domains();

CREATE OR REPLACE FUNCTION lookup_verified_idp_by_domain(p_domain TEXT)
RETURNS TABLE(tenant_id UUID, provider_id UUID, kind TEXT, issuer_url TEXT, client_id TEXT)
LANGUAGE SQL
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT vd.tenant_id, vd.provider_id, vd.kind, vd.issuer_url, vd.client_id
  FROM public.verified_domains vd
  WHERE vd.domain = lower(trim(p_domain))
    AND vd.is_enabled = true
  LIMIT 1;
$$;

REVOKE EXECUTE ON FUNCTION lookup_verified_idp_by_domain(TEXT) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION lookup_verified_idp_by_domain(TEXT) TO rantai_app;

-- =============================================================================
-- 3. User-Level RLS on Private User Tables (fixes Audit M3 same-tenant cross-user leaks)
-- =============================================================================
DROP POLICY chat_sessions_isolation ON chat_sessions;
CREATE POLICY chat_sessions_isolation ON chat_sessions
  USING (tenant_id = app_tenant_id() AND user_id = app_user_id())
  WITH CHECK (tenant_id = app_tenant_id() AND user_id = app_user_id());

DROP POLICY chat_messages_isolation ON chat_messages;
CREATE POLICY chat_messages_isolation ON chat_messages
  USING (
    tenant_id = app_tenant_id()
    AND EXISTS (
      SELECT 1 FROM chat_sessions s
      WHERE s.tenant_id = chat_messages.tenant_id
        AND s.id = chat_messages.session_id
        AND s.user_id = app_user_id()
    )
  )
  WITH CHECK (
    tenant_id = app_tenant_id()
    AND EXISTS (
      SELECT 1 FROM chat_sessions s
      WHERE s.tenant_id = chat_messages.tenant_id
        AND s.id = chat_messages.session_id
        AND s.user_id = app_user_id()
    )
  );

DROP POLICY chat_runs_isolation ON chat_runs;
CREATE POLICY chat_runs_isolation ON chat_runs
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id() AND user_id = app_user_id())
  WITH CHECK (tenant_id = app_tenant_id() AND user_id = app_user_id());

CREATE POLICY chat_runs_maintenance_sweep ON chat_runs
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT ON TABLE tenants TO rantai_maintenance;

DROP POLICY user_personalization_isolation ON user_personalization;
CREATE POLICY user_personalization_isolation ON user_personalization
  USING (tenant_id = app_tenant_id() AND user_id = app_user_id())
  WITH CHECK (tenant_id = app_tenant_id() AND user_id = app_user_id());

DROP POLICY memory_entries_isolation ON memory_entries;
CREATE POLICY memory_entries_isolation ON memory_entries
  USING (tenant_id = app_tenant_id() AND user_id = app_user_id())
  WITH CHECK (tenant_id = app_tenant_id() AND user_id = app_user_id());

DROP POLICY mcp_connections_isolation ON mcp_connections;
CREATE POLICY mcp_connections_isolation ON mcp_connections
  USING (tenant_id = app_tenant_id() AND (user_id IS NULL OR user_id = app_user_id()))
  WITH CHECK (tenant_id = app_tenant_id() AND (user_id IS NULL OR user_id = app_user_id()));
