-- RantAI Agents v2 — MCP hardening wave: annotations, sealed consent, OAuth 2.1 interop, leases
--
-- One migration, because the columns below are read by the same release that writes them:
-- 1. `mcp_tools` records the upstream `annotations` verbatim (untrusted evidence), the last
--    observed input schema, and the admin-owned capability classification that drives the
--    fail-safe write floor.
-- 2. `mcp_invocations` gains the atomically-consumed marker (`consumed_at`), the executed output,
--    and an optional caller-supplied `tool_call_id` so an agent runtime retry is idempotent.
-- 3. `mcp_connections` gains RFC 8707/8414 binding (`oauth_resource`, `oauth_issuer`), confidential
--    DCR client material (sealed secret, token auth method, redirect URI), and the per-connection
--    refresh lease (`refresh_lock_until`, `refresh_generation`) that replaces the process-wide lock.
-- 4. `mcp_oauth_transactions` binds the credential scope, the server security revision, the RFC
--    8707 resource and the issuer into the transaction, so a callback can only write the exact
--    `mcp_connections` row the sign-in started from. `create_mcp_oauth_tx_v3` /
--    `consume_mcp_oauth_tx_v3` are added next to the 0025/0027 helpers so a rolling deploy keeps
--    working.
-- 5. `pipeline_runs` / `pipeline_run_steps` gain the scope mode and the step lease/fencing columns.

-- ---------------------------------------------------------------------------
-- 1. mcp_tools
-- ---------------------------------------------------------------------------

ALTER TABLE mcp_tools
  ADD COLUMN IF NOT EXISTS annotations_json JSONB NOT NULL DEFAULT '{}'::jsonb,
  ADD COLUMN IF NOT EXISTS observed_input_schema JSONB,
  ADD COLUMN IF NOT EXISTS capability_classification TEXT NOT NULL DEFAULT 'unknown'
    CHECK (capability_classification IN ('read_only', 'write', 'destructive', 'unknown'));

-- ---------------------------------------------------------------------------
-- 2. mcp_invocations
-- ---------------------------------------------------------------------------

ALTER TABLE mcp_invocations
  ADD COLUMN IF NOT EXISTS tool_call_id TEXT,
  ADD COLUMN IF NOT EXISTS consumed_at TIMESTAMPTZ,
  ADD COLUMN IF NOT EXISTS output_json JSONB;

-- An agent runtime retry carries the same upstream tool-call id; a second row for it would be a
-- second spendable consent for one model decision.
CREATE UNIQUE INDEX IF NOT EXISTS uq_mcp_invocations_tool_call
  ON mcp_invocations (tenant_id, tool_call_id)
  WHERE tool_call_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_mcp_invocations_consumed
  ON mcp_invocations (tenant_id, actor_user_id, consumed_at)
  WHERE consumed_at IS NULL;

-- ---------------------------------------------------------------------------
-- 3. mcp_connections
-- ---------------------------------------------------------------------------

ALTER TABLE mcp_connections
  ADD COLUMN IF NOT EXISTS oauth_resource TEXT,
  ADD COLUMN IF NOT EXISTS oauth_token_auth_method TEXT NOT NULL DEFAULT 'none'
    CHECK (oauth_token_auth_method IN ('none', 'client_secret_basic', 'client_secret_post')),
  ADD COLUMN IF NOT EXISTS oauth_client_secret_sealed JSONB,
  ADD COLUMN IF NOT EXISTS oauth_redirect_uri TEXT,
  ADD COLUMN IF NOT EXISTS refresh_lock_until TIMESTAMPTZ,
  ADD COLUMN IF NOT EXISTS refresh_generation BIGINT NOT NULL DEFAULT 1;

-- ---------------------------------------------------------------------------
-- 4. mcp_oauth_transactions + v3 helpers
-- ---------------------------------------------------------------------------

ALTER TABLE mcp_oauth_transactions
  ADD COLUMN IF NOT EXISTS credential_scope TEXT NOT NULL DEFAULT 'personal'
    CHECK (credential_scope IN ('personal', 'tenant_service', 'shared_individual')),
  ADD COLUMN IF NOT EXISTS server_security_revision BIGINT NOT NULL DEFAULT 1,
  ADD COLUMN IF NOT EXISTS oauth_resource TEXT,
  ADD COLUMN IF NOT EXISTS oauth_issuer TEXT,
  ADD COLUMN IF NOT EXISTS token_auth_method TEXT NOT NULL DEFAULT 'none';

-- Overload, not a replacement: the 0025 (11-argument) and 0027 (12-argument) signatures stay
-- available so nothing that ran against an older release breaks mid-rollout.
CREATE OR REPLACE FUNCTION create_mcp_oauth_tx_v3(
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
  p_client_secret_sealed JSONB,
  p_credential_scope TEXT,
  p_server_security_revision BIGINT,
  p_oauth_resource TEXT,
  p_oauth_issuer TEXT,
  p_token_auth_method TEXT
) RETURNS VOID
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  INSERT INTO public.mcp_oauth_transactions (
    state_hash, browser_binding_hash, tenant_id, user_id, server_id, token_endpoint,
    client_id, redirect_uri, pkce_verifier_sealed, scopes, expires_at, client_secret_sealed,
    credential_scope, server_security_revision, oauth_resource, oauth_issuer, token_auth_method
  ) VALUES (
    p_state_hash, p_browser_binding_hash, p_tenant_id, p_user_id, p_server_id, p_token_endpoint,
    p_client_id, p_redirect_uri, p_pkce_verifier_sealed, p_scopes, p_expires_at,
    p_client_secret_sealed, p_credential_scope, p_server_security_revision, p_oauth_resource,
    p_oauth_issuer, p_token_auth_method
  );
$$;

REVOKE ALL ON FUNCTION create_mcp_oauth_tx_v3(
  BYTEA, BYTEA, UUID, UUID, UUID, TEXT, TEXT, TEXT, JSONB, TEXT[], TIMESTAMPTZ, JSONB,
  TEXT, BIGINT, TEXT, TEXT, TEXT
) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION create_mcp_oauth_tx_v3(
  BYTEA, BYTEA, UUID, UUID, UUID, TEXT, TEXT, TEXT, JSONB, TEXT[], TIMESTAMPTZ, JSONB,
  TEXT, BIGINT, TEXT, TEXT, TEXT
) TO rantai_app;

-- Single-use consumption, same atomic UPDATE as 0027, plus the scope/revision/resource binding the
-- callback needs to write exactly one `mcp_connections` row.
CREATE OR REPLACE FUNCTION consume_mcp_oauth_tx_v3(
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
  client_secret_sealed JSONB,
  credential_scope TEXT,
  server_security_revision BIGINT,
  oauth_resource TEXT,
  oauth_issuer TEXT,
  token_auth_method TEXT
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
            t.pkce_verifier_sealed, t.scopes, t.client_secret_sealed, t.credential_scope,
            t.server_security_revision, t.oauth_resource, t.oauth_issuer, t.token_auth_method;
$$;

REVOKE ALL ON FUNCTION consume_mcp_oauth_tx_v3(BYTEA, BYTEA, UUID, UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION consume_mcp_oauth_tx_v3(BYTEA, BYTEA, UUID, UUID) TO rantai_app;

-- ---------------------------------------------------------------------------
-- 5. Pipelines (written by Backend Wave B, columns land here so there is one clean migration)
-- ---------------------------------------------------------------------------

ALTER TABLE pipeline_runs
  ADD COLUMN IF NOT EXISTS kb_scope_mode TEXT NOT NULL DEFAULT 'unrestricted'
    CHECK (kb_scope_mode IN ('unrestricted', 'restricted'));

ALTER TABLE pipeline_run_steps
  ADD COLUMN IF NOT EXISTS lease_owner UUID,
  ADD COLUMN IF NOT EXISTS lease_expires_at TIMESTAMPTZ,
  ADD COLUMN IF NOT EXISTS fencing_token BIGINT NOT NULL DEFAULT 0;

CREATE INDEX IF NOT EXISTS idx_pipeline_run_steps_lease
  ON pipeline_run_steps (tenant_id, lease_expires_at)
  WHERE lease_expires_at IS NOT NULL;

-- ---------------------------------------------------------------------------
-- RLS and grants are re-asserted on every altered table: FORCE RLS must stay on, and a table that
-- loses its `rantai_app` grant silently returns zero rows for every tenant session.
-- ---------------------------------------------------------------------------

ALTER TABLE mcp_tools ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_tools FORCE ROW LEVEL SECURITY;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE mcp_tools TO rantai_app;

ALTER TABLE mcp_invocations ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_invocations FORCE ROW LEVEL SECURITY;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE mcp_invocations TO rantai_app;

ALTER TABLE mcp_connections ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_connections FORCE ROW LEVEL SECURITY;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE mcp_connections TO rantai_app;

ALTER TABLE mcp_oauth_transactions ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_oauth_transactions FORCE ROW LEVEL SECURITY;
-- PRIVILEGES, not RLS, are this table's isolation boundary: no tenant role holds ANY table
-- privilege, and the only granted entry point is the SECURITY DEFINER helpers above. The policy
-- is permissive on purpose — FORCE RLS also subjects the definer (the migration role, which owns
-- the table) to policies, and with no applicable policy the helpers would be denied their own
-- INSERT. Since the only roles covered are ones that already hold table privileges, `true` adds
-- nothing an attacker could use.
DROP POLICY IF EXISTS mcp_oauth_transactions_helpers ON mcp_oauth_transactions;
CREATE POLICY mcp_oauth_transactions_helpers ON mcp_oauth_transactions
  FOR ALL TO PUBLIC
  USING (true)
  WITH CHECK (true);
REVOKE ALL ON TABLE mcp_oauth_transactions FROM PUBLIC;
REVOKE ALL ON TABLE mcp_oauth_transactions FROM rantai_app;

ALTER TABLE pipeline_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE pipeline_runs FORCE ROW LEVEL SECURITY;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE pipeline_runs TO rantai_app;

ALTER TABLE pipeline_run_steps ENABLE ROW LEVEL SECURITY;
ALTER TABLE pipeline_run_steps FORCE ROW LEVEL SECURITY;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE pipeline_run_steps TO rantai_app;
