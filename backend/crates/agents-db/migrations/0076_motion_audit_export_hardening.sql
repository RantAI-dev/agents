-- Motion export hardening: immutable cut build identity, attempt-scoped staging with durable orphan
-- tracking, cache generations and fair export tenant selection (audit F11, F12, F15).

-- ---------------------------------------------------------------------------
-- F15: persisted cut identity on the per-version artifact row
-- ---------------------------------------------------------------------------

ALTER TABLE prism_motion_artifacts
  ADD COLUMN IF NOT EXISTS font_manifest_hash TEXT NOT NULL DEFAULT '';
ALTER TABLE prism_motion_artifacts
  ADD COLUMN IF NOT EXISTS normalized_media_sha256 TEXT;
ALTER TABLE prism_motion_artifacts
  ADD COLUMN IF NOT EXISTS approved_at TIMESTAMPTZ;

UPDATE prism_motion_artifacts
SET approved_at = updated_at
WHERE state = 'ready' AND approved_at IS NULL;

-- ---------------------------------------------------------------------------
-- F12: cache generations and durable per-tenant export service time
-- ---------------------------------------------------------------------------

ALTER TABLE prism_motion_exports
  ADD COLUMN IF NOT EXISTS cache_generation INTEGER NOT NULL DEFAULT 1;
ALTER TABLE prism_motion_exports
  DROP CONSTRAINT IF EXISTS ck_prism_motion_exports_generation;
ALTER TABLE prism_motion_exports
  ADD CONSTRAINT ck_prism_motion_exports_generation CHECK (cache_generation > 0);

CREATE TABLE IF NOT EXISTS motion_export_tenant_service (
  tenant_id UUID PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
  last_served_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE motion_export_tenant_service ENABLE ROW LEVEL SECURITY;
ALTER TABLE motion_export_tenant_service FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS motion_export_tenant_service_maintenance
  ON motion_export_tenant_service;
CREATE POLICY motion_export_tenant_service_maintenance ON motion_export_tenant_service
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS motion_export_tenant_service_definer
  ON motion_export_tenant_service;
CREATE POLICY motion_export_tenant_service_definer ON motion_export_tenant_service
  FOR SELECT TO rantai_migrator
  USING (true);

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE motion_export_tenant_service
  TO rantai_maintenance;

-- ---------------------------------------------------------------------------
-- F11: attempt-scoped export staging rows
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS prism_motion_export_staging (
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  prism_id UUID NOT NULL,
  export_id UUID NOT NULL,
  attempt INTEGER NOT NULL CHECK (attempt > 0),
  lease_token UUID NOT NULL,
  object_key TEXT,
  state TEXT NOT NULL DEFAULT 'active'
    CHECK (state IN ('active', 'uploading', 'published', 'orphaned', 'discarded')),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, lease_token),
  CONSTRAINT uq_prism_motion_export_staging_key UNIQUE (tenant_id, object_key)
);

CREATE INDEX IF NOT EXISTS idx_prism_motion_export_staging_due
  ON prism_motion_export_staging (tenant_id, created_at, lease_token);

ALTER TABLE prism_motion_export_staging ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_motion_export_staging FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS prism_motion_export_staging_maintenance
  ON prism_motion_export_staging;
CREATE POLICY prism_motion_export_staging_maintenance ON prism_motion_export_staging
  FOR ALL TO rantai_maintenance
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS prism_motion_export_staging_definer
  ON prism_motion_export_staging;
CREATE POLICY prism_motion_export_staging_definer ON prism_motion_export_staging
  FOR SELECT TO rantai_migrator
  USING (true);

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE prism_motion_export_staging
  TO rantai_maintenance;

-- ---------------------------------------------------------------------------
-- F15/F17: replace due-tenant functions without hardcoded fingerprint strings while keeping
-- 0075's validating-candidate and unavailable-requeue conditions
-- ---------------------------------------------------------------------------

CREATE OR REPLACE FUNCTION motion_due_artifact_tenants()
RETURNS SETOF uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  SELECT DISTINCT tenant_id FROM (
    SELECT v.tenant_id
    FROM public.prism_versions v
    JOIN public.prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id
    LEFT JOIN public.prism_motion_artifacts a
      ON a.tenant_id = v.tenant_id AND a.prism_id = v.prism_id AND a.version = v.version
    WHERE p.kind = 'motion' AND p.deleted_at IS NULL
      AND (
        a.version IS NULL
        OR a.state = 'pending'
        OR (a.state = 'rendering'
            AND (a.claimed_at IS NULL
                 OR a.claimed_at < now() - make_interval(secs => 600)))
        OR (a.state = 'failed' AND a.attempts < 3
            AND a.updated_at < now() - make_interval(secs => 60))
        OR a.state = 'unavailable'
        OR (a.state = 'ready'
            AND a.source_sha256 <> v.content_sha256)
      )
    UNION
    SELECT v.tenant_id
    FROM public.prism_versions v
    JOIN public.prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id
    WHERE p.kind = 'motion' AND p.deleted_at IS NULL
      AND EXISTS (
        SELECT 1 FROM public.prism_comments c
        WHERE c.tenant_id = v.tenant_id AND c.prism_id = v.prism_id
          AND c.parent_id IS NULL AND c.anchor_kind = 'motion' AND c.status = 'open'
          AND c.version < v.version
          AND NOT EXISTS (
            SELECT 1 FROM public.prism_comment_placements pl
            WHERE pl.tenant_id = c.tenant_id AND pl.prism_id = c.prism_id
              AND pl.root_id = c.id AND pl.version = v.version
          )
      )
    UNION
    SELECT p.tenant_id
    FROM public.prism_motion_proposals p
    LEFT JOIN public.prism_motion_proposal_artifacts a
      ON a.tenant_id = p.tenant_id AND a.prism_id = p.prism_id AND a.proposal_id = p.id
    WHERE p.candidate_body IS NOT NULL
      AND p.candidate_digest IS NOT NULL
      AND p.state IN ('validating', 'ready', 'accepted')
      AND (p.state <> 'validating' OR p.expires_at > now())
      AND (
        a.proposal_id IS NULL
        OR a.state = 'pending'
        OR (a.state = 'rendering'
            AND (a.claimed_at IS NULL
                 OR a.claimed_at < now() - make_interval(secs => 600)))
        OR (a.state = 'failed' AND a.attempts < 3
            AND a.updated_at < now() - make_interval(secs => 60))
        OR a.state = 'unavailable'
        OR (a.state = 'ready'
            AND a.source_sha256 <> p.candidate_digest)
      )
  ) due
  ORDER BY tenant_id
$$;

REVOKE ALL ON FUNCTION motion_due_artifact_tenants() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION motion_due_artifact_tenants() TO rantai_maintenance;

CREATE OR REPLACE FUNCTION motion_due_export_tenants()
RETURNS SETOF uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  SELECT due.tenant_id
  FROM (
    SELECT DISTINCT e.tenant_id
    FROM public.prism_motion_exports e
    WHERE (e.status = 'queued' AND (e.cancel_requested OR e.run_after <= now()))
       OR (e.status = 'running'
           AND (e.lease_expires_at IS NULL OR e.lease_expires_at <= now())
           AND (e.attempts >= 3 OR e.cancel_requested = false))
  ) due
  LEFT JOIN public.motion_export_tenant_service s ON s.tenant_id = due.tenant_id
  ORDER BY s.last_served_at ASC NULLS FIRST, due.tenant_id ASC
$$;

REVOKE ALL ON FUNCTION motion_due_export_tenants() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION motion_due_export_tenants() TO rantai_maintenance;

CREATE OR REPLACE FUNCTION motion_due_export_cleanup_tenants()
RETURNS SETOF uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  SELECT DISTINCT due.tenant_id
  FROM (
    SELECT e.tenant_id
    FROM public.prism_motion_exports e
    WHERE e.output_object_key IS NOT NULL
      AND e.output_expired_at IS NULL
      AND (
        (e.status = 'succeeded' AND e.expires_at IS NOT NULL AND e.expires_at <= now())
        OR e.status IN ('failed', 'cancelled')
        OR NOT EXISTS (
          SELECT 1 FROM public.prisms p
          WHERE p.tenant_id = e.tenant_id AND p.id = e.prism_id
            AND p.deleted_at IS NULL
        )
      )
    UNION
    SELECT s.tenant_id
    FROM public.prism_motion_export_staging s
    LEFT JOIN public.prism_motion_exports e
      ON e.tenant_id = s.tenant_id AND e.id = s.export_id
    WHERE s.state <> 'published'
      AND (
        s.object_key IS NULL
        OR NOT EXISTS (
          SELECT 1 FROM public.prism_motion_exports r
          WHERE r.tenant_id = s.tenant_id AND r.output_object_key = s.object_key
        )
      )
      AND (
        s.state IN ('orphaned', 'discarded')
        OR s.created_at < now() - make_interval(secs => 3600)
        OR e.id IS NULL
        OR e.status <> 'running'
        OR e.lease_token IS DISTINCT FROM s.lease_token
        OR e.lease_expires_at IS NULL
        OR e.lease_expires_at <= now()
      )
  ) due
  ORDER BY due.tenant_id
$$;

REVOKE ALL ON FUNCTION motion_due_export_cleanup_tenants() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION motion_due_export_cleanup_tenants() TO rantai_maintenance;

-- ---------------------------------------------------------------------------
-- F11: narrow tenant-scoped RBAC reads so the worker can recheck requester access
-- ---------------------------------------------------------------------------

GRANT SELECT ON TABLE tenant_features TO rantai_maintenance;
GRANT SELECT ON TABLE org_roles TO rantai_maintenance;
GRANT SELECT ON TABLE role_assignments TO rantai_maintenance;
GRANT SELECT ON TABLE org_unit_closure TO rantai_maintenance;
GRANT SELECT ON TABLE org_unit_members TO rantai_maintenance;

DROP POLICY IF EXISTS tenant_features_maintenance_select ON tenant_features;
CREATE POLICY tenant_features_maintenance_select ON tenant_features
  FOR SELECT TO rantai_maintenance
  USING (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS org_roles_maintenance_select ON org_roles;
CREATE POLICY org_roles_maintenance_select ON org_roles
  FOR SELECT TO rantai_maintenance
  USING (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS role_assignments_maintenance_select ON role_assignments;
CREATE POLICY role_assignments_maintenance_select ON role_assignments
  FOR SELECT TO rantai_maintenance
  USING (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS org_unit_closure_maintenance_select ON org_unit_closure;
CREATE POLICY org_unit_closure_maintenance_select ON org_unit_closure
  FOR SELECT TO rantai_maintenance
  USING (tenant_id = app_tenant_id());

DROP POLICY IF EXISTS org_unit_members_maintenance_select ON org_unit_members;
CREATE POLICY org_unit_members_maintenance_select ON org_unit_members
  FOR SELECT TO rantai_maintenance
  USING (tenant_id = app_tenant_id());
