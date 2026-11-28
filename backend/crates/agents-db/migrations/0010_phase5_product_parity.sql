-- RantAI Agents v2 — Phase 5 Product Parity:
-- 1. Persistent user preferences/nickname/work_type for Settings
-- 2. Per-action MCP approval policy (automatic | ask | disabled)
-- 3. Narrow SECURITY DEFINER helpers for public Prism share viewing, self profile update, and admin invite

ALTER TABLE user_personalization
  ADD COLUMN IF NOT EXISTS nickname TEXT NOT NULL DEFAULT '',
  ADD COLUMN IF NOT EXISTS work_type TEXT NOT NULL DEFAULT '',
  ADD COLUMN IF NOT EXISTS preferences_json JSONB NOT NULL DEFAULT '{}'::jsonb;

ALTER TABLE mcp_tools
  ADD COLUMN IF NOT EXISTS approval_policy TEXT NOT NULL DEFAULT 'ask'
    CHECK (approval_policy IN ('automatic', 'ask', 'disabled'));

-- Narrow read-only SECURITY DEFINER lookup for GET /s/{token} (no maintenance pool in agents-server).
CREATE OR REPLACE FUNCTION resolve_prism_public_link(p_token_hash BYTEA)
RETURNS TABLE(
  prism_id UUID,
  title TEXT,
  kind TEXT,
  version INTEGER,
  body_content TEXT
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

  -- Transaction-local tenant context so FORCE RLS on prisms/prism_versions scopes strictly to v_link.tenant_id.
  PERFORM set_config('app.tenant_id', v_link.tenant_id::text, true);

  RETURN QUERY
  SELECT
    p.id,
    p.title,
    p.kind,
    v_link.version,
    pv.body_content
  FROM public.prisms p
  JOIN public.prism_versions pv
    ON pv.tenant_id = p.tenant_id AND pv.prism_id = p.id AND pv.version = v_link.version
  WHERE p.tenant_id = v_link.tenant_id
    AND p.id = v_link.prism_id
    AND p.deleted_at IS NULL
  LIMIT 1;
END;
$$;

-- Narrow self-only SECURITY DEFINER helper so rantai_app can update only the caller's own display_name.
CREATE OR REPLACE FUNCTION update_own_display_name(p_display_name TEXT)
RETURNS VOID
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_user UUID := public.app_user_id();
BEGIN
  IF v_user IS NULL THEN
    RAISE EXCEPTION 'user context required';
  END IF;
  UPDATE public.users
  SET display_name = p_display_name, updated_at = now()
  WHERE id = v_user;
END;
$$;

-- Narrow tenant-scoped invite helper (caller authorization is enforced by Rust RBAC before invoking).
CREATE OR REPLACE FUNCTION invite_tenant_member(
  p_user_id UUID,
  p_membership_id UUID,
  p_email TEXT,
  p_display_name TEXT,
  p_role_slug TEXT
)
RETURNS TABLE(out_user_id UUID, out_email TEXT, out_display_name TEXT, out_role_slug TEXT, out_status TEXT)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_tenant UUID := public.app_tenant_id();
  v_existing UUID;
  v_final_user UUID;
BEGIN
  IF v_tenant IS NULL THEN
    RAISE EXCEPTION 'tenant context required';
  END IF;

  SELECT id INTO v_existing FROM public.users WHERE email_lower = lower(p_email);
  IF v_existing IS NULL THEN
    INSERT INTO public.users (id, email, display_name)
    VALUES (p_user_id, p_email, p_display_name);
    v_final_user := p_user_id;
  ELSE
    v_final_user := v_existing;
  END IF;

  INSERT INTO public.tenant_memberships (id, tenant_id, user_id, role_slug, status)
  VALUES (p_membership_id, v_tenant, v_final_user, p_role_slug, 'active')
  ON CONFLICT (tenant_id, user_id)
  DO UPDATE SET role_slug = EXCLUDED.role_slug, status = 'active', updated_at = now();

  RETURN QUERY
  SELECT u.id, u.email, u.display_name, tm.role_slug, tm.status
  FROM public.users u
  JOIN public.tenant_memberships tm ON tm.user_id = u.id AND tm.tenant_id = v_tenant
  WHERE u.id = v_final_user;
END;
$$;

REVOKE EXECUTE ON FUNCTION resolve_prism_public_link(BYTEA) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION update_own_display_name(TEXT) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION invite_tenant_member(UUID, UUID, TEXT, TEXT, TEXT) FROM PUBLIC;

GRANT EXECUTE ON FUNCTION resolve_prism_public_link(BYTEA) TO rantai_app;
GRANT EXECUTE ON FUNCTION update_own_display_name(TEXT) TO rantai_app;
GRANT EXECUTE ON FUNCTION invite_tenant_member(UUID, UUID, TEXT, TEXT, TEXT) TO rantai_app;
