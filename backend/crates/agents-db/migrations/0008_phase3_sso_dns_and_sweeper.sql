-- RantAI Agents v2 — Phase 3 Security Closure (Opus Audit R2 M5 + L3: DNS TXT proof for SSO domains)
-- Executed ONLY by `rantai_migrator`.

-- M5: rantai_app may NEVER directly set or mutate `identity_providers.verified_domains`.
-- Verified domains may only be appended via `confirm_verified_idp_domain` after DNS TXT proof.
REVOKE INSERT, UPDATE ON TABLE identity_providers FROM rantai_app;

GRANT INSERT (
  id,
  tenant_id,
  kind,
  display_name,
  issuer_url,
  client_id,
  client_secret_envelope,
  pending_domain,
  dns_txt_token,
  is_enabled,
  created_at,
  updated_at
) ON TABLE identity_providers TO rantai_app;

GRANT UPDATE (
  display_name,
  issuer_url,
  client_id,
  client_secret_envelope,
  pending_domain,
  dns_txt_token,
  is_enabled,
  updated_at
) ON TABLE identity_providers TO rantai_app;

-- Confirm a pending SSO domain only when the caller holds the matching DNS TXT verification token.
-- Catches global unique_violation cleanly so another tenant's domain claim never leaks raw DB errors (L3).
CREATE OR REPLACE FUNCTION confirm_verified_idp_domain(
  p_provider_id UUID,
  p_domain TEXT,
  p_expected_token TEXT
) RETURNS TEXT
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_tenant UUID := public.app_tenant_id();
  v_norm_domain TEXT := lower(trim(p_domain));
  v_matched UUID;
BEGIN
  IF v_tenant IS NULL THEN
    RAISE EXCEPTION 'tenant context required';
  END IF;
  IF length(v_norm_domain) < 3 OR length(trim(p_expected_token)) < 8 THEN
    RETURN 'invalid_token';
  END IF;

  SELECT id INTO v_matched
  FROM public.identity_providers
  WHERE tenant_id = v_tenant
    AND id = p_provider_id
    AND lower(trim(COALESCE(pending_domain, ''))) = v_norm_domain
    AND COALESCE(dns_txt_token, '') = p_expected_token
  FOR UPDATE;

  IF NOT FOUND THEN
    RETURN 'invalid_token';
  END IF;

  BEGIN
    UPDATE public.identity_providers
    SET verified_domains = CASE
          WHEN v_norm_domain = ANY(verified_domains) THEN verified_domains
          ELSE array_append(verified_domains, v_norm_domain)
        END,
        pending_domain = NULL,
        updated_at = now()
    WHERE tenant_id = v_tenant AND id = p_provider_id;
  EXCEPTION
    WHEN unique_violation THEN
      RETURN 'domain_taken';
  END;

  RETURN 'confirmed';
END;
$$;

REVOKE EXECUTE ON FUNCTION confirm_verified_idp_domain(UUID, TEXT, TEXT) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION confirm_verified_idp_domain(UUID, TEXT, TEXT) TO rantai_app;
