-- RantAI Agents v2 — Phase B Browser Federation (Cloud social login + Enterprise OIDC SSO)
-- Executed ONLY by `rantai_migrator`.
--
-- TENANCY INVARIANT: password sign-in resolves the OLDEST active membership
-- (`lookup_user_for_signin`). Social sign-in MUST NEVER reuse that projection: a personal Google /
-- Apple / GitHub login always resolves to the dedicated `personal_workspaces` mapping, so a user
-- whose oldest membership is an enterprise tenant can never be dropped into it by social login.

-- =============================================================================
-- 1. Pre-tenant OAuth state (single-use, browser-bound, provider-bound)
-- =============================================================================
CREATE TABLE oauth_states (
  state_hash BYTEA PRIMARY KEY,
  browser_binding_hash BYTEA NOT NULL,
  flow TEXT NOT NULL CHECK (flow IN ('social', 'enterprise_oidc')),
  provider TEXT NOT NULL CHECK (provider IN ('google', 'apple', 'github', 'enterprise_oidc')),
  tenant_id UUID NULL,
  provider_id UUID NULL,
  expected_issuer TEXT NULL,
  expected_client_id TEXT NULL,
  callback_uri TEXT NOT NULL,
  return_route TEXT NOT NULL DEFAULT '/',
  nonce TEXT NULL,
  pkce_verifier TEXT NULL,
  expires_at TIMESTAMPTZ NOT NULL,
  consumed_at TIMESTAMPTZ NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  CONSTRAINT oauth_states_flow_binding CHECK (
    (flow = 'enterprise_oidc'
      AND tenant_id IS NOT NULL
      AND provider_id IS NOT NULL
      AND provider = 'enterprise_oidc')
    OR
    (flow = 'social'
      AND tenant_id IS NULL
      AND provider_id IS NULL
      AND provider IN ('google', 'apple', 'github'))
  ),
  CONSTRAINT fk_oauth_states_provider
    FOREIGN KEY (tenant_id, provider_id)
    REFERENCES identity_providers (tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX idx_oauth_states_expires_at ON oauth_states (expires_at);
REVOKE ALL ON TABLE oauth_states FROM PUBLIC, rantai_app;

-- =============================================================================
-- 2. Social identities (provider + issuer + immutable subject is the identity key)
-- =============================================================================
CREATE TABLE social_identities (
  provider TEXT NOT NULL CHECK (provider IN ('google', 'apple', 'github')),
  issuer TEXT NOT NULL,
  subject TEXT NOT NULL,
  user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  verified_email TEXT NULL,
  email_verified_at TIMESTAMPTZ NULL,
  is_private_relay BOOLEAN NOT NULL DEFAULT false,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (provider, issuer, subject)
);

CREATE INDEX idx_social_identities_user ON social_identities (user_id);
REVOKE ALL ON TABLE social_identities FROM PUBLIC, rantai_app;

-- =============================================================================
-- 3. Personal workspaces (one dedicated tenant per social user, never an enterprise tenant)
-- =============================================================================
CREATE TABLE personal_workspaces (
  user_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  tenant_id UUID UNIQUE NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  CONSTRAINT fk_personal_workspaces_membership
    FOREIGN KEY (tenant_id, user_id) REFERENCES tenant_memberships (tenant_id, user_id)
    ON DELETE CASCADE
);

REVOKE ALL ON TABLE personal_workspaces FROM PUBLIC, rantai_app;

-- =============================================================================
-- 4. Tenant auth policy & session provenance
-- =============================================================================
ALTER TABLE tenants
  ADD COLUMN IF NOT EXISTS require_enterprise_sso BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE tenants
  ADD COLUMN IF NOT EXISTS enterprise_sso_jit_enabled BOOLEAN NOT NULL DEFAULT false;

ALTER TABLE user_sessions
  ADD COLUMN IF NOT EXISTS auth_method TEXT NOT NULL DEFAULT 'password';
ALTER TABLE user_sessions
  ADD COLUMN IF NOT EXISTS auth_provider_id UUID NULL;

-- =============================================================================
-- 5. Pre-tenant SECURITY DEFINER helpers (granted to rantai_app, never PUBLIC)
-- =============================================================================
CREATE OR REPLACE FUNCTION create_oauth_state(
  p_state_hash BYTEA,
  p_binding_hash BYTEA,
  p_flow TEXT,
  p_provider TEXT,
  p_tenant_id UUID,
  p_provider_id UUID,
  p_expected_issuer TEXT,
  p_expected_client_id TEXT,
  p_callback_uri TEXT,
  p_return_route TEXT,
  p_nonce TEXT,
  p_pkce_verifier TEXT,
  p_expires_at TIMESTAMPTZ
) RETURNS VOID
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
BEGIN
  -- Bounded growth: drop rows that expired or were consumed over an hour ago.
  DELETE FROM public.oauth_states
  WHERE expires_at < now() - interval '1 hour'
     OR (consumed_at IS NOT NULL AND consumed_at < now() - interval '1 hour');

  INSERT INTO public.oauth_states (
    state_hash, browser_binding_hash, flow, provider, tenant_id, provider_id,
    expected_issuer, expected_client_id, callback_uri, return_route, nonce,
    pkce_verifier, expires_at
  ) VALUES (
    p_state_hash, p_binding_hash, p_flow, p_provider, p_tenant_id, p_provider_id,
    p_expected_issuer, p_expected_client_id, p_callback_uri,
    COALESCE(NULLIF(btrim(p_return_route), ''), '/'), p_nonce,
    p_pkce_verifier, p_expires_at
  );
END;
$$;

-- Atomic single-use consumption. Exactly one concurrent caller can win: the UPDATE locks the
-- row, and a waiting writer re-evaluates the predicate against the consumed row and matches zero.
CREATE OR REPLACE FUNCTION consume_oauth_state(
  p_state_hash BYTEA,
  p_binding_hash BYTEA,
  p_provider TEXT,
  p_flow TEXT
) RETURNS TABLE(
  tenant_id UUID,
  provider_id UUID,
  expected_issuer TEXT,
  expected_client_id TEXT,
  callback_uri TEXT,
  return_route TEXT,
  nonce TEXT,
  pkce_verifier TEXT
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
BEGIN
  RETURN QUERY
  UPDATE public.oauth_states s
  SET consumed_at = now()
  WHERE s.state_hash = p_state_hash
    AND s.browser_binding_hash = p_binding_hash
    AND s.provider = p_provider
    AND s.flow = p_flow
    AND s.consumed_at IS NULL
    AND s.expires_at > now()
  RETURNING s.tenant_id, s.provider_id, s.expected_issuer, s.expected_client_id,
            s.callback_uri, s.return_route, s.nonce, s.pkce_verifier;
END;
$$;

CREATE OR REPLACE FUNCTION lookup_social_identity(
  p_provider TEXT,
  p_issuer TEXT,
  p_subject TEXT
) RETURNS TABLE(
  user_id UUID,
  display_name TEXT,
  personal_tenant_id UUID,
  membership_status TEXT
)
LANGUAGE SQL
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT si.user_id,
         u.display_name,
         pw.tenant_id,
         m.status
  FROM public.social_identities si
  JOIN public.users u ON u.id = si.user_id
  LEFT JOIN public.personal_workspaces pw ON pw.user_id = si.user_id
  LEFT JOIN public.auth_membership_lookup m
    ON m.user_id = si.user_id AND m.tenant_id = pw.tenant_id
  WHERE si.provider = p_provider
    AND si.issuer = p_issuer
    AND si.subject = p_subject;
$$;

-- One atomic provisioning path for a brand-new social identity. Serialized per identity with a
-- transaction-scoped advisory lock, so two concurrent callbacks for the same subject create ONE
-- user and ONE personal tenant. An existing global email is NEVER silently attached or merged:
-- the caller receives `link_required` and must authenticate and link explicitly.
CREATE OR REPLACE FUNCTION provision_social_user_atomic(
  p_provider TEXT,
  p_issuer TEXT,
  p_subject TEXT,
  p_email TEXT,
  p_display_name TEXT,
  p_is_private_relay BOOLEAN
) RETURNS TABLE(
  status TEXT,
  user_id UUID,
  tenant_id UUID,
  display_name TEXT
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_user UUID;
  v_tenant UUID;
  v_role UUID;
  v_name TEXT;
  v_email TEXT := NULLIF(btrim(p_email), '');
BEGIN
  PERFORM pg_advisory_xact_lock(
    hashtextextended(p_provider || ':' || p_issuer || ':' || p_subject, 0)
  );

  SELECT si.user_id, u.display_name, pw.tenant_id
  INTO v_user, v_name, v_tenant
  FROM public.social_identities si
  JOIN public.users u ON u.id = si.user_id
  LEFT JOIN public.personal_workspaces pw ON pw.user_id = si.user_id
  WHERE si.provider = p_provider
    AND si.issuer = p_issuer
    AND si.subject = p_subject;

  IF FOUND THEN
    RETURN QUERY SELECT 'existing'::text, v_user, v_tenant, v_name;
    RETURN;
  END IF;

  IF v_email IS NULL OR length(v_email) < 3 OR position('@' IN v_email) = 0 THEN
    RETURN QUERY SELECT 'email_required'::text, NULL::uuid, NULL::uuid, NULL::text;
    RETURN;
  END IF;

  IF EXISTS (SELECT 1 FROM public.users u WHERE u.email_lower = lower(v_email)) THEN
    RETURN QUERY SELECT 'link_required'::text, NULL::uuid, NULL::uuid, NULL::text;
    RETURN;
  END IF;

  v_name := COALESCE(NULLIF(btrim(p_display_name), ''), split_part(v_email, '@', 1));
  v_user := gen_random_uuid();
  INSERT INTO public.users (id, email, password_hash, display_name)
  VALUES (v_user, btrim(v_email), NULL, v_name);

  v_tenant := gen_random_uuid();
  INSERT INTO public.tenants (id, slug, name)
  VALUES (v_tenant, 'personal-' || replace(v_tenant::text, '-', ''), v_name || ' Personal');

  -- FORCE RLS applies to the function owner too; pin the new tenant for the tenant-scoped rows.
  PERFORM set_config('app.tenant_id', v_tenant::text, true);
  PERFORM set_config('app.user_id', v_user::text, true);

  INSERT INTO public.tenant_memberships (id, tenant_id, user_id, role_slug, status)
  VALUES (gen_random_uuid(), v_tenant, v_user, 'owner', 'active');

  v_role := gen_random_uuid();
  INSERT INTO public.org_roles (id, tenant_id, slug, name, permissions)
  VALUES (v_role, v_tenant, 'owner', 'Owner', ARRAY['*']);

  INSERT INTO public.role_assignments (id, tenant_id, user_id, role_id)
  VALUES (gen_random_uuid(), v_tenant, v_user, v_role);

  INSERT INTO public.personal_workspaces (user_id, tenant_id) VALUES (v_user, v_tenant);

  INSERT INTO public.social_identities (
    provider, issuer, subject, user_id, verified_email, email_verified_at, is_private_relay
  ) VALUES (
    p_provider, p_issuer, p_subject, v_user, lower(v_email), now(),
    COALESCE(p_is_private_relay, false)
  );

  RETURN QUERY SELECT 'created'::text, v_user, v_tenant, v_name;
END;
$$;

CREATE OR REPLACE FUNCTION lookup_tenant_auth_policy(p_tenant_id UUID)
RETURNS TABLE(require_enterprise_sso BOOLEAN, enterprise_sso_jit_enabled BOOLEAN)
LANGUAGE SQL
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT t.require_enterprise_sso, t.enterprise_sso_jit_enabled
  FROM public.tenants t
  WHERE t.id = p_tenant_id;
$$;

-- Enterprise OIDC sign-in. Existing `user_identities` rows require an ACTIVE membership (a
-- suspended or offboarded membership is never reactivated by signing in). JIT provisioning only
-- happens when the tenant enabled it, the IdP asserted a verified email, and that email domain is
-- one of the provider's DNS-verified domains. An unrelated existing global user is never merged.
CREATE OR REPLACE FUNCTION resolve_enterprise_oidc_login(
  p_tenant_id UUID,
  p_provider_id UUID,
  p_issuer TEXT,
  p_subject TEXT,
  p_email TEXT,
  p_email_verified BOOLEAN,
  p_display_name TEXT
) RETURNS TABLE(
  status TEXT,
  user_id UUID,
  display_name TEXT
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_provider public.identity_providers%ROWTYPE;
  v_user UUID;
  v_status TEXT;
  v_name TEXT;
  v_jit BOOLEAN;
  v_email TEXT := NULLIF(btrim(p_email), '');
  v_domain TEXT;
BEGIN
  PERFORM pg_advisory_xact_lock(
    hashtextextended(p_tenant_id::text || ':' || p_provider_id::text || ':' || p_subject, 0)
  );
  PERFORM set_config('app.tenant_id', p_tenant_id::text, true);

  SELECT * INTO v_provider
  FROM public.identity_providers ip
  WHERE ip.tenant_id = p_tenant_id
    AND ip.id = p_provider_id
    AND ip.is_enabled = true
    AND ip.kind = 'oidc'
    AND ip.issuer_url = p_issuer;

  IF NOT FOUND THEN
    RETURN QUERY SELECT 'provider_disabled'::text, NULL::uuid, NULL::text;
    RETURN;
  END IF;

  SELECT ui.user_id INTO v_user
  FROM public.user_identities ui
  WHERE ui.tenant_id = p_tenant_id
    AND ui.provider_id = p_provider_id
    AND ui.subject = p_subject;

  IF FOUND THEN
    SELECT tm.status INTO v_status
    FROM public.tenant_memberships tm
    WHERE tm.tenant_id = p_tenant_id AND tm.user_id = v_user;
    IF v_status IS DISTINCT FROM 'active' THEN
      RETURN QUERY SELECT 'inactive'::text, NULL::uuid, NULL::text;
      RETURN;
    END IF;
    SELECT u.display_name INTO v_name FROM public.users u WHERE u.id = v_user;
    RETURN QUERY SELECT 'existing'::text, v_user, v_name;
    RETURN;
  END IF;

  SELECT t.enterprise_sso_jit_enabled INTO v_jit FROM public.tenants t WHERE t.id = p_tenant_id;
  IF NOT COALESCE(v_jit, false) THEN
    RETURN QUERY SELECT 'jit_disabled'::text, NULL::uuid, NULL::text;
    RETURN;
  END IF;

  IF NOT COALESCE(p_email_verified, false) OR v_email IS NULL THEN
    RETURN QUERY SELECT 'email_unverified'::text, NULL::uuid, NULL::text;
    RETURN;
  END IF;

  v_domain := lower(split_part(v_email, '@', 2));
  IF NOT (v_domain = ANY(v_provider.verified_domains)) THEN
    RETURN QUERY SELECT 'domain_not_verified'::text, NULL::uuid, NULL::text;
    RETURN;
  END IF;

  IF EXISTS (SELECT 1 FROM public.users u WHERE u.email_lower = lower(v_email)) THEN
    RETURN QUERY SELECT 'link_required'::text, NULL::uuid, NULL::text;
    RETURN;
  END IF;

  v_name := COALESCE(NULLIF(btrim(p_display_name), ''), split_part(v_email, '@', 1));
  v_user := gen_random_uuid();
  INSERT INTO public.users (id, email, password_hash, display_name)
  VALUES (v_user, btrim(v_email), NULL, v_name);

  INSERT INTO public.tenant_memberships (id, tenant_id, user_id, role_slug, status)
  VALUES (gen_random_uuid(), p_tenant_id, v_user, 'member', 'active');

  INSERT INTO public.user_identities (id, tenant_id, provider_id, user_id, subject)
  VALUES (gen_random_uuid(), p_tenant_id, p_provider_id, v_user, p_subject);

  RETURN QUERY SELECT 'created'::text, v_user, v_name;
END;
$$;

REVOKE EXECUTE ON FUNCTION create_oauth_state(
  BYTEA, BYTEA, TEXT, TEXT, UUID, UUID, TEXT, TEXT, TEXT, TEXT, TEXT, TEXT, TIMESTAMPTZ
) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION consume_oauth_state(BYTEA, BYTEA, TEXT, TEXT) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION lookup_social_identity(TEXT, TEXT, TEXT) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION provision_social_user_atomic(TEXT, TEXT, TEXT, TEXT, TEXT, BOOLEAN) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION lookup_tenant_auth_policy(UUID) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION resolve_enterprise_oidc_login(
  UUID, UUID, TEXT, TEXT, TEXT, BOOLEAN, TEXT
) FROM PUBLIC;

GRANT EXECUTE ON FUNCTION create_oauth_state(
  BYTEA, BYTEA, TEXT, TEXT, UUID, UUID, TEXT, TEXT, TEXT, TEXT, TEXT, TEXT, TIMESTAMPTZ
) TO rantai_app;
GRANT EXECUTE ON FUNCTION consume_oauth_state(BYTEA, BYTEA, TEXT, TEXT) TO rantai_app;
GRANT EXECUTE ON FUNCTION lookup_social_identity(TEXT, TEXT, TEXT) TO rantai_app;
GRANT EXECUTE ON FUNCTION provision_social_user_atomic(TEXT, TEXT, TEXT, TEXT, TEXT, BOOLEAN) TO rantai_app;
GRANT EXECUTE ON FUNCTION lookup_tenant_auth_policy(UUID) TO rantai_app;
GRANT EXECUTE ON FUNCTION resolve_enterprise_oidc_login(
  UUID, UUID, TEXT, TEXT, TEXT, BOOLEAN, TEXT
) TO rantai_app;
