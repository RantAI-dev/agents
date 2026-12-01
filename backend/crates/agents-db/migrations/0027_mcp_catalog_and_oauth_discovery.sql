-- RantAI Agents v2 — MCP Wave 3: built-in catalog + zero-config OAuth 2.1 discovery
--
-- 1. `tenant_mcp_policies.disabled_catalog_ids` lets an admin switch an individual built-in
--    catalog entry off for the whole tenant, without touching every member's server row.
-- 2. `mcp_servers.catalog_id` records which built-in entry a server was created from, so a second
--    "Connect" click reuses the existing server instead of creating a duplicate.
-- 3. `mcp_oauth_transactions.client_secret_sealed` carries the sealed client secret that an
--    RFC 7591 dynamic client registration may return. `create_mcp_oauth_tx` gains a 12-argument
--    overload and `consume_mcp_oauth_tx` returns the extra column; the 11-argument form defined in
--    0025 keeps working for callers that never register a confidential client.

ALTER TABLE tenant_mcp_policies
  ADD COLUMN IF NOT EXISTS disabled_catalog_ids TEXT[] NOT NULL DEFAULT ARRAY[]::text[];

ALTER TABLE mcp_servers
  ADD COLUMN IF NOT EXISTS catalog_id TEXT;

CREATE INDEX IF NOT EXISTS idx_mcp_servers_tenant_catalog
  ON mcp_servers (tenant_id, catalog_id)
  WHERE catalog_id IS NOT NULL;

ALTER TABLE mcp_oauth_transactions
  ADD COLUMN IF NOT EXISTS client_secret_sealed JSONB;

-- Overload, not a replacement: the 11-argument signature stays available so nothing that ran
-- against 0025 breaks if it is still deployed mid-rollout.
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
  p_expires_at TIMESTAMPTZ,
  p_client_secret_sealed JSONB
) RETURNS VOID
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  INSERT INTO public.mcp_oauth_transactions (
    state_hash, browser_binding_hash, tenant_id, user_id, server_id, token_endpoint,
    client_id, redirect_uri, pkce_verifier_sealed, scopes, expires_at, client_secret_sealed
  ) VALUES (
    p_state_hash, p_browser_binding_hash, p_tenant_id, p_user_id, p_server_id, p_token_endpoint,
    p_client_id, p_redirect_uri, p_pkce_verifier_sealed, p_scopes, p_expires_at,
    p_client_secret_sealed
  );
$$;

REVOKE ALL ON FUNCTION create_mcp_oauth_tx(
  BYTEA, BYTEA, UUID, UUID, UUID, TEXT, TEXT, TEXT, JSONB, TEXT[], TIMESTAMPTZ, JSONB
) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION create_mcp_oauth_tx(
  BYTEA, BYTEA, UUID, UUID, UUID, TEXT, TEXT, TEXT, JSONB, TEXT[], TIMESTAMPTZ, JSONB
) TO rantai_app;

-- The return type changes, so the function has to be dropped rather than replaced. The body is
-- 0025's, plus the client secret column.
DROP FUNCTION IF EXISTS consume_mcp_oauth_tx(BYTEA, BYTEA, UUID, UUID);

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
  scopes TEXT[],
  client_secret_sealed JSONB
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
            t.pkce_verifier_sealed, t.scopes, t.client_secret_sealed;
$$;

REVOKE ALL ON FUNCTION consume_mcp_oauth_tx(BYTEA, BYTEA, UUID, UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION consume_mcp_oauth_tx(BYTEA, BYTEA, UUID, UUID) TO rantai_app;
