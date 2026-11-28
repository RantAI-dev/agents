-- RantAI Agents v2 — Security Hardening Round 1 (Opus 5.5 Independent Audit Fixes H4, H7, Audit TRUNCATE)
-- Executed ONLY by `rantai_migrator`.

-- H4: Revoke default PUBLIC EXECUTE on every SECURITY DEFINER pre-tenant function.
REVOKE EXECUTE ON FUNCTION lookup_session_tenant(BYTEA) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION register_session_token(BYTEA, UUID, UUID, UUID, TEXT, TEXT, TIMESTAMPTZ) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION lookup_session_token(BYTEA, TEXT, TEXT) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION revoke_session_lookups(UUID) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION lookup_user_for_signin(TEXT) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION lookup_verified_idp_by_domain(TEXT) FROM PUBLIC;

ALTER DEFAULT PRIVILEGES FOR ROLE rantai_migrator REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;

-- Re-grant narrow EXECUTE strictly to rantai_app (drop obsolete unscoped lookup_session_tenant).
GRANT EXECUTE ON FUNCTION register_session_token(BYTEA, UUID, UUID, UUID, TEXT, TEXT, TIMESTAMPTZ) TO rantai_app;
GRANT EXECUTE ON FUNCTION lookup_session_token(BYTEA, TEXT, TEXT) TO rantai_app;
GRANT EXECUTE ON FUNCTION revoke_session_lookups(UUID) TO rantai_app;
GRANT EXECUTE ON FUNCTION lookup_user_for_signin(TEXT) TO rantai_app;
GRANT EXECUTE ON FUNCTION lookup_verified_idp_by_domain(TEXT) TO rantai_app;
-- Retain lookup_session_tenant strictly for rantai_app M0 compatibility until retired
GRANT EXECUTE ON FUNCTION lookup_session_tenant(BYTEA) TO rantai_app;

-- H7: Restrict rantai_app UPDATE on global `users` table to non-privilege display columns only.
REVOKE UPDATE ON TABLE users FROM rantai_app;
GRANT UPDATE (display_name, updated_at) ON TABLE users TO rantai_app;

-- Block TRUNCATE on append-only audit_events as well as UPDATE/DELETE.
CREATE TRIGGER trg_audit_events_no_truncate
  BEFORE TRUNCATE ON audit_events
  FOR EACH STATEMENT EXECUTE FUNCTION forbid_audit_mutation();
