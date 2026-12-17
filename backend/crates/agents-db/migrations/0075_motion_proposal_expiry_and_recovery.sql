-- Motion recovery: abandoned proposal expiry and unavailable-artifact recovery with the same
-- digest/engine, plus candidate artifacts that now wait in `validating` until verified.

CREATE INDEX IF NOT EXISTS idx_prism_motion_proposals_expiry_due
  ON prism_motion_proposals (tenant_id, expires_at)
  WHERE state IN ('queued', 'generating', 'validating', 'ready')
    AND accepted_version IS NULL;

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
            AND (a.source_sha256 <> v.content_sha256
                 OR a.engine_fingerprint <> 'motion-engine/1'))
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
            AND (a.source_sha256 <> p.candidate_digest
                 OR a.engine_fingerprint <> 'motion-engine/1'))
      )
  ) due
  ORDER BY tenant_id
$$;

REVOKE ALL ON FUNCTION motion_due_artifact_tenants() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION motion_due_artifact_tenants() TO rantai_maintenance;

CREATE OR REPLACE FUNCTION motion_due_proposal_tenants()
RETURNS SETOF uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  SELECT DISTINCT tenant_id
  FROM public.prism_motion_proposals
  WHERE (
      expires_at <= now()
      AND accepted_version IS NULL
      AND state IN ('queued', 'generating', 'validating', 'ready')
    )
    OR (
      expires_at > now()
      AND (
        (state = 'queued'
         AND updated_at < now() - make_interval(secs => 180))
        OR (state IN ('generating', 'validating')
            AND (claimed_at IS NULL
                 OR claimed_at < now() - make_interval(secs => 180)))
      )
    )
  ORDER BY tenant_id
$$;

REVOKE ALL ON FUNCTION motion_due_proposal_tenants() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION motion_due_proposal_tenants() TO rantai_maintenance;

-- The worker re-authorizes the acting editor against the same 5-layer RBAC path before every
-- model dispatch. These tenant-scoped reads are required under FORCE RLS; no write grant is added.
GRANT SELECT ON TABLE platform_settings, tenant_features, role_assignments, org_roles,
  org_unit_closure, org_unit_members TO rantai_maintenance;
