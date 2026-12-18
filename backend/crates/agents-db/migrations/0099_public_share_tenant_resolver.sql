-- Public share and email-invite shells render pinned asset media through the same resolver as
-- authenticated previews. They need the link's tenant id so the tenant transaction reads only
-- that tenant's asset pins; returning it alongside the existing version fields keeps the token
-- lookup as the single pre-tenant SECURITY DEFINER entry point.

DROP FUNCTION IF EXISTS resolve_prism_public_link_v2(BYTEA);
CREATE FUNCTION resolve_prism_public_link_v2(p_token_hash BYTEA)
RETURNS TABLE(
  tenant_id UUID,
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
    v_link.tenant_id,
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

REVOKE EXECUTE ON FUNCTION resolve_prism_public_link_v2(BYTEA) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION resolve_prism_public_link_v2(BYTEA) TO rantai_app;

DROP FUNCTION IF EXISTS resolve_prism_email_invite(BYTEA);
CREATE FUNCTION resolve_prism_email_invite(p_token_hash BYTEA)
RETURNS TABLE(
  tenant_id UUID,
  prism_id UUID,
  title TEXT,
  kind TEXT,
  version INTEGER,
  body_content TEXT,
  design_snapshot_json JSONB,
  invited_email TEXT
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_inv RECORD;
BEGIN
  SELECT i.tenant_id, i.prism_id, i.version, i.email
    INTO v_inv
  FROM public.prism_email_invites i
  WHERE i.token_hash = p_token_hash
    AND i.status = 'pending'
    AND i.expires_at > now()
  LIMIT 1;

  IF NOT FOUND THEN
    RETURN;
  END IF;

  PERFORM set_config('app.tenant_id', v_inv.tenant_id::text, true);

  RETURN QUERY
  SELECT
    v_inv.tenant_id,
    p.id,
    p.title,
    p.kind,
    v_inv.version,
    pv.body_content,
    pv.design_snapshot_json,
    v_inv.email
  FROM public.prisms p
  JOIN public.prism_versions pv
    ON pv.tenant_id = p.tenant_id AND pv.prism_id = p.id AND pv.version = v_inv.version
  WHERE p.tenant_id = v_inv.tenant_id
    AND p.id = v_inv.prism_id
    AND p.deleted_at IS NULL
  LIMIT 1;
END;
$$;

REVOKE EXECUTE ON FUNCTION resolve_prism_email_invite(BYTEA) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION resolve_prism_email_invite(BYTEA) TO rantai_app;
