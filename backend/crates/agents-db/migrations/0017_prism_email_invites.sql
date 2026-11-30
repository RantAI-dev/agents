-- RantAI Agents v2 — Per-Email Prism Invites (external & not-yet-joined collaborators)
-- Supports inviting any valid email address with Can view / Can edit / Admin,
-- hashed 256-bit invite links (`/s/invite/{token}`), revocation, and auto-claim.

CREATE TABLE IF NOT EXISTS prism_email_invites (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  email TEXT NOT NULL,
  access_level TEXT NOT NULL CHECK (access_level IN ('view', 'edit', 'admin')),
  invited_by_user_id UUID NOT NULL REFERENCES users(id),
  token_hash BYTEA NOT NULL UNIQUE,
  version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
  status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'accepted', 'revoked')),
  expires_at TIMESTAMPTZ NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT fk_prism_email_invites_prism
    FOREIGN KEY (tenant_id, prism_id) REFERENCES prisms(tenant_id, id) ON DELETE CASCADE
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_prism_email_invites_pending_unique
  ON prism_email_invites (tenant_id, prism_id, lower(email))
  WHERE status = 'pending';

CREATE INDEX IF NOT EXISTS idx_prism_email_invites_lookup_email
  ON prism_email_invites (tenant_id, lower(email))
  WHERE status = 'pending';

ALTER TABLE prism_email_invites ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_email_invites FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_email_invites_isolation ON prism_email_invites;
CREATE POLICY prism_email_invites_isolation ON prism_email_invites
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_email_invites_maintenance ON prism_email_invites;
CREATE POLICY prism_email_invites_maintenance ON prism_email_invites
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- Narrow SELECT policy for rantai_migrator so the SECURITY DEFINER token resolver can map
-- a 256-bit token_hash to its tenant_id before setting app.tenant_id; rantai_app stays tenant-isolated.
DROP POLICY IF EXISTS prism_email_invites_definer_lookup ON prism_email_invites;
CREATE POLICY prism_email_invites_definer_lookup ON prism_email_invites
  FOR SELECT TO rantai_migrator
  USING (true);

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_email_invites TO rantai_app;
GRANT SELECT, UPDATE, DELETE ON TABLE prism_email_invites TO rantai_maintenance;

-- Narrow read-only SECURITY DEFINER resolver for GET /s/invite/{token}.
CREATE OR REPLACE FUNCTION resolve_prism_email_invite(p_token_hash BYTEA)
RETURNS TABLE(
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
