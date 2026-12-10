-- The tenant's own safety-model endpoint (`docs/design/decision-engine.md` §4.2, §10 decision 8).
--
-- The guard endpoint carries a secret, so it cannot live in the AI policy JSONB: it gets its own
-- one-row-per-tenant table, the API key sealed with `agents-crypto` (AAD binds tenant, table, row and
-- column, so a ciphertext copied elsewhere fails to open). The API is write-only for the key; the
-- read path reports only whether one is set.
--
-- Shaped like `tenant_ai_policies` (0032): `ENABLE` + `FORCE ROW LEVEL SECURITY` with the standard
-- `app_tenant_id()` policy, and grants to `rantai_app`. `tenant_id` is the primary key, so the RLS
-- lookup and the uniqueness rule are the same index and no second one is needed.

CREATE TABLE tenant_guard_endpoints (
  tenant_id UUID PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
  base_url TEXT NOT NULL CHECK (char_length(base_url) BETWEEN 8 AND 2048),
  model TEXT NOT NULL CHECK (char_length(model) BETWEEN 1 AND 200),
  -- Sealed envelope (`agents_crypto::seal`). NULL means the endpoint needs no bearer token.
  api_key_envelope JSONB NULL,
  timeout_ms INT NOT NULL DEFAULT 1500 CHECK (timeout_ms BETWEEN 200 AND 10000),
  updated_by UUID NULL REFERENCES users(id),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE tenant_guard_endpoints ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_guard_endpoints FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_guard_endpoints_isolation ON tenant_guard_endpoints
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- A tenant endpoint is deletable: removing it returns the tenant to the platform default.
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE tenant_guard_endpoints TO rantai_app;
