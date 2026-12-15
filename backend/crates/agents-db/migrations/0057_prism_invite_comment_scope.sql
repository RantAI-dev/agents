-- Scope guest comments to the version named on the invite and stop exposing workspace authors'
-- ids and email addresses to external reviewers.

CREATE OR REPLACE FUNCTION list_prism_invite_comments(p_token_hash BYTEA)
RETURNS TABLE(
  id UUID,
  prism_id UUID,
  version INTEGER,
  parent_id UUID,
  author_user_id UUID,
  author_label TEXT,
  author_email TEXT,
  anchor_kind TEXT,
  anchor_json JSONB,
  body TEXT,
  status TEXT,
  resolved_in_version INTEGER,
  created_at TIMESTAMPTZ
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
    c.id,
    c.prism_id,
    c.version,
    c.parent_id,
    NULL::UUID AS author_user_id,
    c.author_label,
    CASE
      WHEN c.author_user_id IS NULL AND lower(c.author_email) = lower(v_inv.email)
        THEN c.author_email
    END AS author_email,
    c.anchor_kind,
    c.anchor_json,
    c.body,
    c.status,
    c.resolved_in_version,
    c.created_at
  FROM public.prism_comments c
  WHERE c.tenant_id = v_inv.tenant_id
    AND c.prism_id = v_inv.prism_id
    AND c.version = v_inv.version
  ORDER BY c.created_at ASC
  LIMIT 200;
END;
$$;

CREATE OR REPLACE FUNCTION create_prism_invite_comment(
  p_token_hash BYTEA,
  p_comment_id UUID,
  p_body TEXT,
  p_anchor_kind TEXT,
  p_anchor_json JSONB,
  p_parent_id UUID
)
RETURNS TABLE(
  id UUID,
  prism_id UUID,
  version INTEGER,
  parent_id UUID,
  author_user_id UUID,
  author_label TEXT,
  author_email TEXT,
  anchor_kind TEXT,
  anchor_json JSONB,
  body TEXT,
  status TEXT,
  resolved_in_version INTEGER,
  created_at TIMESTAMPTZ
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_inv RECORD;
  v_parent_ok BOOLEAN := true;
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

  IF p_parent_id IS NOT NULL THEN
    SELECT EXISTS(
      SELECT 1 FROM public.prism_comments pc
      WHERE pc.tenant_id = v_inv.tenant_id
        AND pc.prism_id = v_inv.prism_id
        AND pc.id = p_parent_id
        AND pc.version = v_inv.version
    ) INTO v_parent_ok;
    IF NOT v_parent_ok THEN
      RETURN;
    END IF;
  END IF;

  INSERT INTO public.prism_comments (
    id, tenant_id, prism_id, version, parent_id,
    author_user_id, author_label, author_email,
    anchor_kind, anchor_json, body, status
  )
  VALUES (
    p_comment_id, v_inv.tenant_id, v_inv.prism_id, v_inv.version, p_parent_id,
    NULL, v_inv.email, v_inv.email,
    COALESCE(NULLIF(p_anchor_kind, ''), 'general'),
    COALESCE(p_anchor_json, '{}'::jsonb),
    p_body,
    'open'
  );

  RETURN QUERY
  SELECT
    c.id,
    c.prism_id,
    c.version,
    c.parent_id,
    c.author_user_id,
    c.author_label,
    c.author_email,
    c.anchor_kind,
    c.anchor_json,
    c.body,
    c.status,
    c.resolved_in_version,
    c.created_at
  FROM public.prism_comments c
  WHERE c.tenant_id = v_inv.tenant_id
    AND c.id = p_comment_id
  LIMIT 1;
END;
$$;

REVOKE EXECUTE ON FUNCTION list_prism_invite_comments(BYTEA) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION create_prism_invite_comment(BYTEA, UUID, TEXT, TEXT, JSONB, UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION list_prism_invite_comments(BYTEA) TO rantai_app;
GRANT EXECUTE ON FUNCTION create_prism_invite_comment(BYTEA, UUID, TEXT, TEXT, JSONB, UUID) TO rantai_app;
