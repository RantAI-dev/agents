-- RantAI Agents v2 — MCP Wave 2: sealed credentials, sharing, OAuth 2.1 & tenant governance
-- 1. `mcp_connections` becomes a write-only credential store with explicit auth kinds/status.
-- 2. `mcp_delegations` records explicit `shared_individual` grants separate from ACL `resource_grants`.
-- 3. `mcp_oauth_transactions` holds 5-minute single-use PKCE transactions that the app can only
--    touch through SECURITY DEFINER helpers (no direct table grants, so a state row can never be
--    listed or forged by a tenant session).
-- 4. `tenant_mcp_policies` is the admin governance floor for personal servers, origins and
--    shared delegation.

ALTER TABLE mcp_connections
  ADD COLUMN IF NOT EXISTS auth_kind TEXT NOT NULL DEFAULT 'bearer'
    CHECK (auth_kind IN ('none', 'bearer', 'api_key', 'custom_headers', 'oauth2')),
  ADD COLUMN IF NOT EXISTS header_names TEXT[] NOT NULL DEFAULT ARRAY[]::text[],
  ADD COLUMN IF NOT EXISTS oauth_issuer TEXT,
  ADD COLUMN IF NOT EXISTS oauth_token_url TEXT,
  ADD COLUMN IF NOT EXISTS oauth_client_id TEXT,
  ADD COLUMN IF NOT EXISTS oauth_scopes TEXT[] NOT NULL DEFAULT ARRAY[]::text[],
  ADD COLUMN IF NOT EXISTS oauth_expires_at TIMESTAMPTZ,
  ADD COLUMN IF NOT EXISTS status TEXT NOT NULL DEFAULT 'connected'
    CHECK (status IN ('connected', 'needs_reauth', 'error', 'disconnected')),
  ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

-- At most one personal connection per member and one service connection per server. Backfilling
-- leaves legacy duplicates untouched; the API always writes through ON CONFLICT below.
CREATE UNIQUE INDEX IF NOT EXISTS uq_mcp_connections_personal
  ON mcp_connections (tenant_id, server_id, user_id)
  WHERE user_id IS NOT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS uq_mcp_connections_service
  ON mcp_connections (tenant_id, server_id)
  WHERE user_id IS NULL;

CREATE TABLE mcp_delegations (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  server_id UUID NOT NULL,
  tool_id UUID,
  owner_user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  grantee_principal_kind TEXT NOT NULL
    CHECK (grantee_principal_kind IN ('user', 'org_unit', 'tenant')),
  grantee_principal_id UUID NOT NULL,
  expires_at TIMESTAMPTZ,
  revoked_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  UNIQUE (tenant_id, server_id, tool_id, grantee_principal_kind, grantee_principal_id),
  CONSTRAINT fk_mcp_delegations_server
    FOREIGN KEY (tenant_id, server_id) REFERENCES mcp_servers(tenant_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_mcp_delegations_tool
    FOREIGN KEY (tenant_id, tool_id) REFERENCES mcp_tools(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX idx_mcp_delegations_grantee
  ON mcp_delegations (tenant_id, grantee_principal_kind, grantee_principal_id)
  WHERE revoked_at IS NULL;

ALTER TABLE mcp_delegations ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_delegations FORCE ROW LEVEL SECURITY;
CREATE POLICY mcp_delegations_isolation ON mcp_delegations
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE mcp_delegations TO rantai_app;

-- Rules are evaluated only by the SECURITY DEFINER helpers below; a tenant session must never be
-- able to read another member's pending state or PKCE verifier.
CREATE TABLE mcp_oauth_transactions (
  state_hash BYTEA PRIMARY KEY,
  browser_binding_hash BYTEA NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  server_id UUID NOT NULL,
  token_endpoint TEXT NOT NULL,
  client_id TEXT NOT NULL,
  redirect_uri TEXT NOT NULL,
  pkce_verifier_sealed JSONB NOT NULL,
  scopes TEXT[] NOT NULL,
  expires_at TIMESTAMPTZ NOT NULL,
  consumed_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  CONSTRAINT fk_mcp_oauth_tx_server
    FOREIGN KEY (tenant_id, server_id) REFERENCES mcp_servers(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX idx_mcp_oauth_tx_expiry ON mcp_oauth_transactions (expires_at);

REVOKE ALL ON TABLE mcp_oauth_transactions FROM PUBLIC;
REVOKE ALL ON TABLE mcp_oauth_transactions FROM rantai_app;

CREATE OR REPLACE FUNCTION create_mcp_oauth_tx(
  p_state_hash BYTEA,
  p_browser_binding_hash BYTEA,
  p_tenant_id UUID,
  p_user_id UUID,
  p_server_id UUID,
  p_token_endpoint TEXT,
  p_client_id TEXT,
  p_redirect_uri TEXT,
  p_pkce_verifier_sealed JSONB,
  p_scopes TEXT[],
  p_expires_at TIMESTAMPTZ
) RETURNS VOID
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  INSERT INTO public.mcp_oauth_transactions (
    state_hash, browser_binding_hash, tenant_id, user_id, server_id, token_endpoint,
    client_id, redirect_uri, pkce_verifier_sealed, scopes, expires_at
  ) VALUES (
    p_state_hash, p_browser_binding_hash, p_tenant_id, p_user_id, p_server_id, p_token_endpoint,
    p_client_id, p_redirect_uri, p_pkce_verifier_sealed, p_scopes, p_expires_at
  );
$$;

REVOKE ALL ON FUNCTION create_mcp_oauth_tx(
  BYTEA, BYTEA, UUID, UUID, UUID, TEXT, TEXT, TEXT, JSONB, TEXT[], TIMESTAMPTZ
) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION create_mcp_oauth_tx(
  BYTEA, BYTEA, UUID, UUID, UUID, TEXT, TEXT, TEXT, JSONB, TEXT[], TIMESTAMPTZ
) TO rantai_app;

-- Single-use consumption: the UPDATE ... WHERE consumed_at IS NULL is atomic, and the browser
-- binding hash plus tenant/user/server tuple must all match, so a leaked callback URL alone is
-- useless without the originating browser.
CREATE OR REPLACE FUNCTION consume_mcp_oauth_tx(
  p_state_hash BYTEA,
  p_browser_binding_hash BYTEA,
  p_tenant_id UUID,
  p_user_id UUID
) RETURNS TABLE (
  server_id UUID,
  token_endpoint TEXT,
  client_id TEXT,
  redirect_uri TEXT,
  pkce_verifier_sealed JSONB,
  scopes TEXT[]
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  UPDATE public.mcp_oauth_transactions t
  SET consumed_at = now()
  WHERE t.state_hash = p_state_hash
    AND t.browser_binding_hash = p_browser_binding_hash
    AND t.tenant_id = p_tenant_id
    AND t.user_id = p_user_id
    AND t.consumed_at IS NULL
    AND t.expires_at > now()
  RETURNING t.server_id, t.token_endpoint, t.client_id, t.redirect_uri,
            t.pkce_verifier_sealed, t.scopes;
$$;

REVOKE ALL ON FUNCTION consume_mcp_oauth_tx(BYTEA, BYTEA, UUID, UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION consume_mcp_oauth_tx(BYTEA, BYTEA, UUID, UUID) TO rantai_app;

CREATE TABLE tenant_mcp_policies (
  tenant_id UUID PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
  allow_personal_servers BOOLEAN NOT NULL DEFAULT true,
  require_approval_for_writes BOOLEAN NOT NULL DEFAULT true,
  allow_shared_delegation BOOLEAN NOT NULL DEFAULT false,
  -- Empty means "any public HTTPS origin"; a non-empty list is a strict origin allowlist.
  allowed_origins TEXT[] NOT NULL DEFAULT ARRAY[]::text[],
  updated_by UUID REFERENCES users(id),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE tenant_mcp_policies ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_mcp_policies FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_mcp_policies_isolation ON tenant_mcp_policies
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE tenant_mcp_policies TO rantai_app;
