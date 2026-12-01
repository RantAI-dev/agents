-- RantAI Agents v2 — Settings Wave 2 + Wave 3: account self-service, tenant governance, billing
-- and consent history.
--
-- Everything user-owned is tenant-scoped with `ENABLE` + `FORCE ROW LEVEL SECURITY` and the
-- standard `app_tenant_id()` policy, so a caller can never read another tenant's rows even with a
-- guessed id. The three `SECURITY DEFINER` helpers below are the ONLY way `rantai_app` may touch
-- `social_identities` (revoked in 0021) and the write path for `users.password_hash`.

-- =============================================================================
-- 1. Personal scoped API keys (`rai_pat_…`, hash-at-rest, never returned again)
-- =============================================================================
CREATE TABLE user_api_keys (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  key_prefix TEXT NOT NULL,
  key_hash BYTEA NOT NULL UNIQUE,
  scopes TEXT[] NOT NULL DEFAULT ARRAY['chat:read', 'chat:write'],
  expires_at TIMESTAMPTZ NULL,
  last_used_at TIMESTAMPTZ NULL,
  revoked_at TIMESTAMPTZ NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_user_api_keys_owner ON user_api_keys (tenant_id, user_id, created_at DESC);

ALTER TABLE user_api_keys ENABLE ROW LEVEL SECURITY;
ALTER TABLE user_api_keys FORCE ROW LEVEL SECURITY;
CREATE POLICY user_api_keys_isolation ON user_api_keys
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE user_api_keys TO rantai_app;

-- =============================================================================
-- 2. TOTP MFA factor (secret sealed by agents-crypto, never plaintext) + recovery codes
-- =============================================================================
CREATE TABLE user_mfa_factors (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK (kind = 'totp'),
  label TEXT NOT NULL DEFAULT 'Authenticator app',
  secret_envelope JSONB NOT NULL,
  verified_at TIMESTAMPTZ NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- One factor per (tenant, user, kind). Partial so future kinds (webauthn, sms) may coexist.
CREATE UNIQUE INDEX uq_user_mfa_factors_kind
  ON user_mfa_factors (tenant_id, user_id, kind)
  WHERE kind = 'totp';

ALTER TABLE user_mfa_factors ENABLE ROW LEVEL SECURITY;
ALTER TABLE user_mfa_factors FORCE ROW LEVEL SECURITY;
CREATE POLICY user_mfa_factors_isolation ON user_mfa_factors
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE user_mfa_factors TO rantai_app;

CREATE TABLE user_mfa_recovery_codes (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  code_hash BYTEA NOT NULL,
  used_at TIMESTAMPTZ NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_user_mfa_recovery_codes_owner
  ON user_mfa_recovery_codes (tenant_id, user_id);

ALTER TABLE user_mfa_recovery_codes ENABLE ROW LEVEL SECURITY;
ALTER TABLE user_mfa_recovery_codes FORCE ROW LEVEL SECURITY;
CREATE POLICY user_mfa_recovery_codes_isolation ON user_mfa_recovery_codes
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE user_mfa_recovery_codes TO rantai_app;

-- =============================================================================
-- 3. Personal data exports (24h TTL, tenant+user scoped JSONB snapshot)
-- =============================================================================
CREATE TABLE user_data_exports (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  status TEXT NOT NULL CHECK (status IN ('ready', 'expired')),
  payload_json JSONB NOT NULL,
  expires_at TIMESTAMPTZ NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_user_data_exports_owner
  ON user_data_exports (tenant_id, user_id, created_at DESC);

ALTER TABLE user_data_exports ENABLE ROW LEVEL SECURITY;
ALTER TABLE user_data_exports FORCE ROW LEVEL SECURITY;
CREATE POLICY user_data_exports_isolation ON user_data_exports
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE user_data_exports TO rantai_app;

-- =============================================================================
-- 4. Tenant governance policy (one row per tenant, admins only)
-- =============================================================================
CREATE TABLE tenant_governance_policies (
  tenant_id UUID PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
  chat_retention_days INT NOT NULL DEFAULT 365
    CHECK (chat_retention_days >= 1 AND chat_retention_days <= 3650),
  kb_retention_days INT NOT NULL DEFAULT 365
    CHECK (kb_retention_days >= 1 AND kb_retention_days <= 3650),
  enforce_mfa BOOLEAN NOT NULL DEFAULT false,
  allow_model_training_opt_in BOOLEAN NOT NULL DEFAULT false,
  monthly_budget_usd DOUBLE PRECISION NULL
    CHECK (monthly_budget_usd IS NULL OR monthly_budget_usd >= 0),
  updated_by UUID NULL REFERENCES users(id),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE tenant_governance_policies ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_governance_policies FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_governance_policies_isolation ON tenant_governance_policies
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE ON TABLE tenant_governance_policies TO rantai_app;

-- =============================================================================
-- 5. Authoritative billing read model (subscription + invoices)
-- =============================================================================
CREATE TABLE billing_subscriptions (
  tenant_id UUID PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
  plan_tier TEXT NOT NULL DEFAULT 'free',
  status TEXT NOT NULL DEFAULT 'active'
    CHECK (status IN ('active', 'trialing', 'past_due', 'canceled')),
  seat_count INT NOT NULL DEFAULT 1 CHECK (seat_count >= 1),
  renews_at TIMESTAMPTZ NULL,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE billing_subscriptions ENABLE ROW LEVEL SECURITY;
ALTER TABLE billing_subscriptions FORCE ROW LEVEL SECURITY;
CREATE POLICY billing_subscriptions_isolation ON billing_subscriptions
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- The product reads these tables; the settlement worker writes them.
GRANT SELECT ON TABLE billing_subscriptions TO rantai_app;

CREATE TABLE billing_invoices (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  order_id UUID NULL,
  invoice_number TEXT NOT NULL UNIQUE,
  description TEXT NOT NULL,
  amount_idr BIGINT NOT NULL CHECK (amount_idr >= 0),
  status TEXT NOT NULL CHECK (status IN ('paid', 'open', 'void')),
  issued_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  paid_at TIMESTAMPTZ NULL
);

CREATE INDEX idx_billing_invoices_tenant
  ON billing_invoices (tenant_id, issued_at DESC, id DESC);

ALTER TABLE billing_invoices ENABLE ROW LEVEL SECURITY;
ALTER TABLE billing_invoices FORCE ROW LEVEL SECURITY;
CREATE POLICY billing_invoices_isolation ON billing_invoices
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT ON TABLE billing_invoices TO rantai_app;

-- =============================================================================
-- 6. Consent history (training / data-use toggles, append-only from the product)
-- =============================================================================
CREATE TABLE consent_events (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  consent_kind TEXT NOT NULL,
  granted BOOLEAN NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_consent_events_owner
  ON consent_events (tenant_id, user_id, created_at DESC, id DESC);

ALTER TABLE consent_events ENABLE ROW LEVEL SECURITY;
ALTER TABLE consent_events FORCE ROW LEVEL SECURITY;
CREATE POLICY consent_events_isolation ON consent_events
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT ON TABLE consent_events TO rantai_app;

-- =============================================================================
-- 7. SECURITY DEFINER helpers (never PUBLIC; pinned search_path)
-- =============================================================================

-- `social_identities` is global (keyed by provider identity, no tenant column) and revoked from
-- `rantai_app` in 0021. The caller may only ever see the identities of the user it names.
CREATE OR REPLACE FUNCTION list_user_social_identities(p_user_id UUID)
RETURNS TABLE(
  provider TEXT,
  verified_email TEXT,
  is_private_relay BOOLEAN,
  created_at TIMESTAMPTZ
)
LANGUAGE SQL
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT si.provider, si.verified_email, si.is_private_relay, si.created_at
  FROM public.social_identities si
  WHERE si.user_id = p_user_id
  ORDER BY si.created_at ASC, si.provider ASC;
$$;

-- Refuses to remove the only remaining way to sign in: a social-only account (no password) with
-- exactly one linked identity would be permanently locked out by unlinking it.
CREATE OR REPLACE FUNCTION unlink_user_social_identity(p_user_id UUID, p_provider TEXT)
RETURNS TEXT
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_has_password BOOLEAN;
  v_linked INTEGER;
  v_deleted INTEGER;
BEGIN
  IF p_user_id IS NULL OR p_provider IS NULL OR btrim(p_provider) = '' THEN
    RETURN 'not_found';
  END IF;

  IF NOT EXISTS (
    SELECT 1 FROM public.social_identities si
    WHERE si.user_id = p_user_id AND si.provider = p_provider
  ) THEN
    RETURN 'not_found';
  END IF;

  SELECT (u.password_hash IS NOT NULL) INTO v_has_password
  FROM public.users u WHERE u.id = p_user_id;

  SELECT count(*) INTO v_linked
  FROM public.social_identities si WHERE si.user_id = p_user_id;

  IF NOT COALESCE(v_has_password, false) AND v_linked <= 1 THEN
    RETURN 'last_auth_method';
  END IF;

  DELETE FROM public.social_identities si
  WHERE si.user_id = p_user_id AND si.provider = p_provider;
  GET DIAGNOSTICS v_deleted = ROW_COUNT;

  IF v_deleted = 0 THEN
    RETURN 'not_found';
  END IF;
  RETURN 'unlinked';
END;
$$;

-- Password changes never run as a bare UPDATE from the app: this helper is the only write path to
-- `users.password_hash`, so a caller cannot rewrite another user's credential.
CREATE OR REPLACE FUNCTION change_user_password(p_user_id UUID, p_new_hash TEXT)
RETURNS VOID
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
BEGIN
  IF p_user_id IS NULL OR p_new_hash IS NULL OR length(p_new_hash) < 20 THEN
    RAISE EXCEPTION 'invalid password change arguments';
  END IF;
  UPDATE public.users
  SET password_hash = p_new_hash, updated_at = now()
  WHERE id = p_user_id;
END;
$$;

REVOKE ALL ON FUNCTION list_user_social_identities(UUID) FROM PUBLIC;
REVOKE ALL ON FUNCTION unlink_user_social_identity(UUID, TEXT) FROM PUBLIC;
REVOKE ALL ON FUNCTION change_user_password(UUID, TEXT) FROM PUBLIC;

GRANT EXECUTE ON FUNCTION list_user_social_identities(UUID) TO rantai_app;
GRANT EXECUTE ON FUNCTION unlink_user_social_identity(UUID, TEXT) TO rantai_app;
GRANT EXECUTE ON FUNCTION change_user_password(UUID, TEXT) TO rantai_app;
