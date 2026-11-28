-- RantAI Agents v2 — Phase 2 Security Hardening Round 2 (Opus Audit R2: H1, H2, M1-M4, M6-M8, L2)
-- Executed ONLY by `rantai_migrator`. Zero BYPASSRLS required.

-- =============================================================================
-- 1. H1: Server-side single-use MCP approvals table (FORCE RLS + actor isolation)
-- =============================================================================
CREATE TABLE mcp_approvals (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  actor_user_id UUID NOT NULL REFERENCES users(id),
  server_id UUID NOT NULL,
  tool_name TEXT NOT NULL,
  resource_version INTEGER NOT NULL CHECK (resource_version >= 0),
  tool_schema_sha256 TEXT NOT NULL,
  jcs_args_hash TEXT NOT NULL,
  expires_at TIMESTAMPTZ NOT NULL,
  consumed_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

ALTER TABLE mcp_approvals ENABLE ROW LEVEL SECURITY;
ALTER TABLE mcp_approvals FORCE ROW LEVEL SECURITY;
CREATE POLICY mcp_approvals_isolation ON mcp_approvals
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id() AND actor_user_id = app_user_id())
  WITH CHECK (tenant_id = app_tenant_id() AND actor_user_id = app_user_id());

GRANT SELECT, INSERT, UPDATE ON TABLE mcp_approvals TO rantai_app;

-- =============================================================================
-- 2. H2 + M1 + M8: Atomic SECURITY DEFINER billing & public-link functions
--    Eliminates raw MAINTENANCE_DATABASE_URL usage inside internet-facing agents-server.
-- =============================================================================
CREATE OR REPLACE FUNCTION create_payment_order_for_app(
  p_order_id UUID,
  p_external_order_id TEXT,
  p_amount_idr BIGINT,
  p_credits_granted BIGINT
) RETURNS TABLE(r_order_id UUID, r_external_order_id TEXT, r_amount_idr BIGINT, r_credits_granted BIGINT, r_status TEXT)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_tenant UUID := public.app_tenant_id();
BEGIN
  IF v_tenant IS NULL THEN
    RAISE EXCEPTION 'tenant context required';
  END IF;

  INSERT INTO public.payment_orders
    (id, tenant_id, external_order_id, amount_idr, credits_granted, status)
  VALUES
    (p_order_id, v_tenant, p_external_order_id, p_amount_idr, p_credits_granted, 'pending')
  ON CONFLICT (external_order_id) DO NOTHING;

  RETURN QUERY
  SELECT po.id, po.external_order_id, po.amount_idr, po.credits_granted, po.status
  FROM public.payment_orders po
  WHERE po.external_order_id = p_external_order_id
    AND po.tenant_id = v_tenant;
END;
$$;

CREATE OR REPLACE FUNCTION settle_midtrans_order(
  p_external_order_id TEXT,
  p_event_id UUID,
  p_grant_id UUID,
  p_event_status TEXT,
  p_payload_sha256 BYTEA,
  p_gross_amount_idr BIGINT
) RETURNS TABLE(outcome TEXT, credited BOOLEAN)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_order RECORD;
  v_event_inserted UUID;
  v_order_updated UUID;
BEGIN
  SELECT id, tenant_id, amount_idr, credits_granted, status
    INTO v_order
  FROM public.payment_orders
  WHERE external_order_id = p_external_order_id
  FOR UPDATE;

  IF NOT FOUND THEN
    RETURN QUERY SELECT 'not_found'::TEXT, false;
    RETURN;
  END IF;

  IF v_order.amount_idr <> p_gross_amount_idr THEN
    RETURN QUERY SELECT 'amount_mismatch'::TEXT, false;
    RETURN;
  END IF;

  INSERT INTO public.payment_events (id, order_id, status, payload_sha256)
  VALUES (p_event_id, v_order.id, p_event_status, p_payload_sha256)
  ON CONFLICT (order_id, status) DO NOTHING
  RETURNING id INTO v_event_inserted;

  IF v_event_inserted IS NULL THEN
    RETURN QUERY SELECT 'duplicate'::TEXT, false;
    RETURN;
  END IF;

  IF p_event_status = 'settled' THEN
    UPDATE public.payment_orders
    SET status = 'settled', updated_at = now()
    WHERE id = v_order.id AND status = 'pending'
    RETURNING id INTO v_order_updated;

    IF v_order_updated IS NOT NULL THEN
      PERFORM set_config('app.tenant_id', v_order.tenant_id::text, true);
      INSERT INTO public.credit_grants
        (id, tenant_id, bucket_kind, initial_credits, remaining_credits, created_at)
      VALUES
        (p_grant_id, v_order.tenant_id, 'topup', v_order.credits_granted, v_order.credits_granted, now());
      RETURN QUERY SELECT 'settled'::TEXT, true;
      RETURN;
    END IF;
  END IF;

  RETURN QUERY SELECT p_event_status, false;
END;
$$;

CREATE OR REPLACE FUNCTION create_prism_public_link_for_app(
  p_token_hash BYTEA,
  p_prism_id UUID,
  p_version INTEGER,
  p_expires_at TIMESTAMPTZ
) RETURNS VOID
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
  v_tenant UUID := public.app_tenant_id();
BEGIN
  IF v_tenant IS NULL THEN
    RAISE EXCEPTION 'tenant context required';
  END IF;

  INSERT INTO public.prism_public_links (token_hash, tenant_id, prism_id, version, expires_at)
  VALUES (p_token_hash, v_tenant, p_prism_id, p_version, p_expires_at);
END;
$$;

REVOKE EXECUTE ON FUNCTION create_payment_order_for_app(UUID, TEXT, BIGINT, BIGINT) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION settle_midtrans_order(TEXT, UUID, UUID, TEXT, BYTEA, BIGINT) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION create_prism_public_link_for_app(BYTEA, UUID, INTEGER, TIMESTAMPTZ) FROM PUBLIC;

GRANT EXECUTE ON FUNCTION create_payment_order_for_app(UUID, TEXT, BIGINT, BIGINT) TO rantai_app;
GRANT EXECUTE ON FUNCTION settle_midtrans_order(TEXT, UUID, UUID, TEXT, BYTEA, BIGINT) TO rantai_app;
GRANT EXECUTE ON FUNCTION create_prism_public_link_for_app(BYTEA, UUID, INTEGER, TIMESTAMPTZ) TO rantai_app;

-- =============================================================================
-- 3. M4: Scope chat_sessions/chat_messages RLS to rantai_app + maintenance sweep policy
-- =============================================================================
DROP POLICY chat_sessions_isolation ON chat_sessions;
CREATE POLICY chat_sessions_isolation ON chat_sessions
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id() AND user_id = app_user_id())
  WITH CHECK (tenant_id = app_tenant_id() AND user_id = app_user_id());

CREATE POLICY chat_sessions_maintenance_sweep ON chat_sessions
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY chat_messages_isolation ON chat_messages;
CREATE POLICY chat_messages_isolation ON chat_messages
  FOR ALL TO rantai_app
  USING (
    tenant_id = app_tenant_id()
    AND EXISTS (
      SELECT 1 FROM chat_sessions s
      WHERE s.tenant_id = chat_messages.tenant_id
        AND s.id = chat_messages.session_id
        AND s.user_id = app_user_id()
    )
  )
  WITH CHECK (
    tenant_id = app_tenant_id()
    AND EXISTS (
      SELECT 1 FROM chat_sessions s
      WHERE s.tenant_id = chat_messages.tenant_id
        AND s.id = chat_messages.session_id
        AND s.user_id = app_user_id()
    )
  );

CREATE POLICY chat_messages_maintenance_sweep ON chat_messages
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- =============================================================================
-- 4. L2: Keep auth_membership_lookup clean if (user_id, tenant_id) changes on UPDATE
-- =============================================================================
CREATE OR REPLACE FUNCTION sync_auth_membership_lookup() RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    DELETE FROM public.auth_membership_lookup
    WHERE user_id = OLD.user_id AND tenant_id = OLD.tenant_id;
    RETURN OLD;
  END IF;

  IF TG_OP = 'UPDATE' AND (OLD.user_id <> NEW.user_id OR OLD.tenant_id <> NEW.tenant_id) THEN
    DELETE FROM public.auth_membership_lookup
    WHERE user_id = OLD.user_id AND tenant_id = OLD.tenant_id;
  END IF;

  INSERT INTO public.auth_membership_lookup (user_id, tenant_id, status, created_at)
  VALUES (NEW.user_id, NEW.tenant_id, NEW.status, NEW.created_at)
  ON CONFLICT (user_id, tenant_id)
  DO UPDATE SET status = EXCLUDED.status;
  RETURN NEW;
END;
$$;

REVOKE EXECUTE ON FUNCTION sync_auth_membership_lookup() FROM PUBLIC;
