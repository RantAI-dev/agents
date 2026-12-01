-- RantAI Agents v2 — Knowledge Wave 2 & 3: verifiable evidence, content-hash deduplication,
-- the remote-deletion outbox, and enterprise corpus connectors with idempotent sync.
--
-- TENANCY INVARIANT: every table below carries `tenant_id` and a fail-closed RLS policy. Evidence
-- quotes are cached text lifted out of a document, so a row here is as sensitive as the document
-- itself: reading it MUST re-check the KB grant AND the document ACL at read time (see
-- `routes_kb_mcp::kb_evidence::get_evidence`), never trust the cached quote.
--
-- `app_tenant_id()` is `NULLIF(current_setting('app.tenant_id', true), '')::uuid` (see 0001), so a
-- connection with no tenant set matches nothing instead of matching everything.

-- =============================================================================
-- 1. Document content hashes (exact-duplicate detection inside one KB)
-- =============================================================================
ALTER TABLE kb_documents ADD COLUMN IF NOT EXISTS content_sha256 TEXT;

-- Scoped to one KB: the same bytes in two different KBs are two independent documents, and the
-- cross-KB lookup must never be able to widen a tenant's duplicate scan.
CREATE INDEX IF NOT EXISTS idx_kb_documents_tenant_kb_sha256
  ON kb_documents (tenant_id, kb_id, content_sha256)
  WHERE content_sha256 IS NOT NULL;

-- =============================================================================
-- 2. Verifiable evidence items (one row per citation handed to a model or a user)
-- =============================================================================
CREATE TABLE IF NOT EXISTS kb_evidence_items (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  kb_id UUID NOT NULL,
  -- Deliberately not a FK: an evidence row is an immutable receipt of what was cited, and it must
  -- survive the document being deleted. Readers re-resolve the document and refuse when it is gone.
  doc_id UUID NOT NULL,
  doc_version TEXT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('chunk', 'table_query', 'section')),
  title TEXT NOT NULL,
  filename TEXT NOT NULL DEFAULT '',
  page_number INT NOT NULL DEFAULT 1,
  section_id TEXT NULL,
  quote TEXT NOT NULL DEFAULT '',
  table_receipt JSONB NULL,
  score DOUBLE PRECISION NOT NULL DEFAULT 0,
  created_by UUID NOT NULL REFERENCES users(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  -- Composite FK, matching `kb_documents`: `knowledge_base_refs` is keyed by `(tenant_id, id)`,
  -- and the composite form makes a cross-tenant `kb_id` unrepresentable rather than just unlikely.
  CONSTRAINT fk_kb_evidence_items_kb
    FOREIGN KEY (tenant_id, kb_id) REFERENCES knowledge_base_refs (tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_kb_evidence_items_scope
  ON kb_evidence_items (tenant_id, kb_id, doc_id);

ALTER TABLE kb_evidence_items ENABLE ROW LEVEL SECURITY;
ALTER TABLE kb_evidence_items FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS kb_evidence_items_isolation ON kb_evidence_items;
CREATE POLICY kb_evidence_items_isolation ON kb_evidence_items
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE kb_evidence_items TO rantai_app;

-- =============================================================================
-- 3. Remote deletion outbox (a failed upstream delete is retried, never silently dropped)
-- =============================================================================
CREATE TABLE IF NOT EXISTS kb_deletion_outbox (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  resource_kind TEXT NOT NULL CHECK (resource_kind IN ('kb', 'document')),
  local_id UUID NOT NULL,
  kb_id UUID NULL,
  external_kb_id TEXT NOT NULL,
  external_doc_id TEXT NULL,
  attempts INT NOT NULL DEFAULT 0,
  last_error TEXT NULL,
  completed_at TIMESTAMPTZ NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Partial index: the reconcile worker only ever scans the pending tail.
CREATE INDEX IF NOT EXISTS idx_kb_deletion_outbox_pending
  ON kb_deletion_outbox (tenant_id, completed_at)
  WHERE completed_at IS NULL;

ALTER TABLE kb_deletion_outbox ENABLE ROW LEVEL SECURITY;
ALTER TABLE kb_deletion_outbox FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS kb_deletion_outbox_isolation ON kb_deletion_outbox;
CREATE POLICY kb_deletion_outbox_isolation ON kb_deletion_outbox
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE kb_deletion_outbox TO rantai_app;

-- =============================================================================
-- 4. Enterprise corpus connectors
-- =============================================================================
CREATE TABLE IF NOT EXISTS kb_connectors (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  kb_id UUID NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('url_crawl', 's3_bucket', 'webhook_feed', 'git_repo')),
  name TEXT NOT NULL,
  config_json JSONB NOT NULL DEFAULT '{}'::jsonb,
  schedule_cron TEXT NULL,
  status TEXT NOT NULL DEFAULT 'idle' CHECK (status IN ('idle', 'syncing', 'error', 'paused')),
  last_sync_at TIMESTAMPTZ NULL,
  last_error TEXT NULL,
  created_by UUID NOT NULL REFERENCES users(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  CONSTRAINT fk_kb_connectors_kb
    FOREIGN KEY (tenant_id, kb_id) REFERENCES knowledge_base_refs (tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_kb_connectors_kb
  ON kb_connectors (tenant_id, kb_id, created_at DESC);

ALTER TABLE kb_connectors ENABLE ROW LEVEL SECURITY;
ALTER TABLE kb_connectors FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS kb_connectors_isolation ON kb_connectors;
CREATE POLICY kb_connectors_isolation ON kb_connectors
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE kb_connectors TO rantai_app;

-- =============================================================================
-- 5. Connector sync runs (idempotent per `(tenant, connector, idempotency_key)`)
-- =============================================================================
CREATE TABLE IF NOT EXISTS kb_sync_runs (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  connector_id UUID NOT NULL REFERENCES kb_connectors(id) ON DELETE CASCADE,
  kb_id UUID NOT NULL,
  idempotency_key TEXT NULL,
  status TEXT NOT NULL CHECK (status IN ('running', 'completed', 'partial', 'failed')),
  items_total INT NOT NULL DEFAULT 0,
  items_indexed INT NOT NULL DEFAULT 0,
  items_deduped INT NOT NULL DEFAULT 0,
  items_failed INT NOT NULL DEFAULT 0,
  error_summary TEXT NULL,
  started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  finished_at TIMESTAMPTZ NULL,
  CONSTRAINT fk_kb_sync_runs_kb
    FOREIGN KEY (tenant_id, kb_id) REFERENCES knowledge_base_refs (tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_kb_sync_runs_connector
  ON kb_sync_runs (tenant_id, connector_id, started_at DESC);

-- The uniqueness is what makes a replayed sync idempotent under concurrency: two pods racing the
-- same key cannot both create a run, so the loser reads the winner's run instead of double-indexing.
CREATE UNIQUE INDEX IF NOT EXISTS uq_kb_sync_runs_idempotency
  ON kb_sync_runs (tenant_id, connector_id, idempotency_key)
  WHERE idempotency_key IS NOT NULL;

ALTER TABLE kb_sync_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE kb_sync_runs FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS kb_sync_runs_isolation ON kb_sync_runs;
CREATE POLICY kb_sync_runs_isolation ON kb_sync_runs
  FOR ALL TO rantai_app
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE kb_sync_runs TO rantai_app;
