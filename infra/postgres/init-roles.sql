-- RantAI Agents v2 — Three-Role PostgreSQL 18 Security & Timeout Bootstrap
-- 1. rantai_migrator: owns schema & runs migrations (never used by runtime queries)
-- 2. rantai_app: NOSUPERUSER NOBYPASSRLS runtime application role
-- 3. rantai_maintenance: background rollups, partition creation, dead-lease sweeper

CREATE EXTENSION IF NOT EXISTS vector;
CREATE EXTENSION IF NOT EXISTS pg_trgm;
CREATE EXTENSION IF NOT EXISTS pg_stat_statements;

DO $$
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'rantai_migrator') THEN
    CREATE ROLE rantai_migrator LOGIN PASSWORD 'rantai_migrator_dev' NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'rantai_app') THEN
    CREATE ROLE rantai_app LOGIN PASSWORD 'rantai_app_dev' NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'rantai_maintenance') THEN
    CREATE ROLE rantai_maintenance LOGIN PASSWORD 'rantai_maintenance_dev' NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS;
  END IF;
END
$$;

-- Role-level timeout guardrails (blueprint §6.3)
ALTER ROLE rantai_app SET statement_timeout = '15s';
ALTER ROLE rantai_app SET lock_timeout = '3s';
ALTER ROLE rantai_app SET idle_in_transaction_session_timeout = '10s';
ALTER ROLE rantai_app SET transaction_timeout = '30s';

ALTER ROLE rantai_migrator SET lock_timeout = '2s';

ALTER ROLE rantai_maintenance SET statement_timeout = '60s';
ALTER ROLE rantai_maintenance SET lock_timeout = '5s';
ALTER ROLE rantai_maintenance SET idle_in_transaction_session_timeout = '15s';

-- Schema ownership: rantai_migrator owns public objects so FORCE RLS applies cleanly to rantai_app
GRANT CONNECT ON DATABASE rantai_agents TO rantai_migrator, rantai_app, rantai_maintenance;
GRANT USAGE, CREATE ON SCHEMA public TO rantai_migrator;
GRANT USAGE ON SCHEMA public TO rantai_app, rantai_maintenance;
ALTER SCHEMA public OWNER TO rantai_migrator;
