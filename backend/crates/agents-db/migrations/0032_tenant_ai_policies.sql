-- RantAI Agents v2 — the tenant AI policy document (`docs/design/decision-engine.md` §7).
--
-- One versioned policy per tenant, shaped like `tenant_governance_policies` (0023) and
-- `tenant_feature_policies` (0029): a single row keyed by `tenant_id`, protected by
-- `ENABLE` + `FORCE ROW LEVEL SECURITY` with the standard `app_tenant_id()` policy and grants to
-- `rantai_app`. The document itself is a typed JSONB (`agents-core::ai_policy::AiPolicy`), not a
-- column per setting, because the recognizer, deny-topic and safety-category lists are bounded
-- arrays that the domain validator already checks.
--
-- A missing row means `AiPolicy::default()` at version 0: the product behaves as if the defaults
-- were set, and the first PATCH materialises the row at version 1.
--
-- `ai_policy_versions` is the append-only history, one row per accepted version, so a decision
-- record stamped with a policy version can always be traced to the exact document that produced
-- it. It is written in the same transaction as the current row, never updated, and never deleted.

-- ---------------------------------------------------------------------------
-- 1. tenant_ai_policies — the current document
-- ---------------------------------------------------------------------------

CREATE TABLE tenant_ai_policies (
  tenant_id UUID PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
  policy JSONB NOT NULL,
  version INT NOT NULL CHECK (version >= 1),
  updated_by UUID NULL REFERENCES users(id),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE tenant_ai_policies ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_ai_policies FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_ai_policies_isolation ON tenant_ai_policies
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE ON TABLE tenant_ai_policies TO rantai_app;

-- ---------------------------------------------------------------------------
-- 2. ai_policy_versions — append-only history
-- ---------------------------------------------------------------------------

CREATE TABLE ai_policy_versions (
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  version INT NOT NULL CHECK (version >= 1),
  policy JSONB NOT NULL,
  updated_by UUID NULL REFERENCES users(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, version)
);

ALTER TABLE ai_policy_versions ENABLE ROW LEVEL SECURITY;
ALTER TABLE ai_policy_versions FORCE ROW LEVEL SECURITY;
CREATE POLICY ai_policy_versions_isolation ON ai_policy_versions
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- No UPDATE or DELETE: history is append-only, so a decision record can never point at a version
-- whose document changed or vanished.
GRANT SELECT, INSERT ON TABLE ai_policy_versions TO rantai_app;
