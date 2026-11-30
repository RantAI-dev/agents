-- RantAI Agents v2 — Prism Collaborative & AI-Fix Comments (FORCE RLS)
-- Supports visual element pins, text quotes, code line anchors, threaded replies,
-- version resolution tracking, workspace RBAC access, and personal invite guest comments.

CREATE TABLE IF NOT EXISTS prism_comments (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
  parent_id UUID,
  author_user_id UUID REFERENCES users(id),
  author_label TEXT NOT NULL,
  author_email TEXT,
  anchor_kind TEXT NOT NULL DEFAULT 'general'
    CHECK (anchor_kind IN ('element', 'text', 'code_line', 'general')),
  anchor_json JSONB NOT NULL DEFAULT '{}'::jsonb,
  body TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'resolved')),
  resolved_in_version INTEGER CHECK (resolved_in_version IS NULL OR resolved_in_version > 0),
  resolved_by_user_id UUID REFERENCES users(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_prism_comments_prism
    FOREIGN KEY (tenant_id, prism_id) REFERENCES prisms(tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_prism_comments_parent
    FOREIGN KEY (tenant_id, parent_id) REFERENCES prism_comments(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_prism_comments_prism_created
  ON prism_comments (tenant_id, prism_id, created_at ASC);

CREATE INDEX IF NOT EXISTS idx_prism_comments_prism_status
  ON prism_comments (tenant_id, prism_id, status);

ALTER TABLE prism_comments ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_comments FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_comments_isolation ON prism_comments;
CREATE POLICY prism_comments_isolation ON prism_comments
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_comments_maintenance ON prism_comments;
CREATE POLICY prism_comments_maintenance ON prism_comments
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- SECURITY DEFINER helpers run as rantai_migrator and ALWAYS set app.tenant_id first.
DROP POLICY IF EXISTS prism_comments_definer ON prism_comments;
CREATE POLICY prism_comments_definer ON prism_comments
  FOR ALL TO rantai_migrator
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_comments TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE prism_comments TO rantai_maintenance;

-- Narrow SECURITY DEFINER reader for invited external reviewers on /s/invite/{token}/comments.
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
  SELECT i.tenant_id, i.prism_id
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
    AND c.prism_id = v_inv.prism_id
  ORDER BY c.created_at ASC
  LIMIT 200;
END;
$$;

-- Narrow SECURITY DEFINER writer for invited external reviewers on /s/invite/{token}/comments.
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
