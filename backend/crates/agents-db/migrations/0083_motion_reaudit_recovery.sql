-- Motion re-audit recovery: validating candidates are recovered by media verification, never by
-- generation reclaim or exhausted-attempt failure. Due-tenant discovery mirrors the per-tenant
-- claim/failure predicates and sees expired proposals under the definer policy.

DROP POLICY IF EXISTS prism_motion_proposals_definer_motion_sweep ON prism_motion_proposals;
CREATE POLICY prism_motion_proposals_definer_motion_sweep ON prism_motion_proposals
  FOR SELECT TO rantai_migrator
  USING (
    (state IN ('queued', 'generating', 'validating') AND expires_at > now())
    OR (
      expires_at <= now()
      AND accepted_version IS NULL
      AND state IN ('queued', 'generating', 'validating', 'ready')
    )
    OR (
      candidate_body IS NOT NULL
      AND candidate_digest IS NOT NULL
      AND state IN ('ready', 'accepted')
    )
  );

DROP POLICY IF EXISTS prism_motion_proposal_artifacts_definer_motion_sweep
  ON prism_motion_proposal_artifacts;
CREATE POLICY prism_motion_proposal_artifacts_definer_motion_sweep
  ON prism_motion_proposal_artifacts
  FOR SELECT TO rantai_migrator
  USING (
    EXISTS (
      SELECT 1 FROM public.prism_motion_proposals p
      WHERE p.tenant_id = prism_motion_proposal_artifacts.tenant_id
        AND p.prism_id = prism_motion_proposal_artifacts.prism_id
        AND p.id = prism_motion_proposal_artifacts.proposal_id
        AND p.candidate_body IS NOT NULL
        AND p.candidate_digest IS NOT NULL
        AND p.state IN ('validating', 'ready', 'accepted')
        AND (p.state <> 'validating' OR p.expires_at > now())
    )
  );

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
        OR (state = 'generating'
            AND (claimed_at IS NULL
                 OR claimed_at < now() - make_interval(secs => 180)))
      )
    )
  ORDER BY tenant_id
$$;

REVOKE ALL ON FUNCTION motion_due_proposal_tenants() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION motion_due_proposal_tenants() TO rantai_maintenance;

-- Dispatch rebuilds read the published head and approved asset metadata from the maintenance
-- worker role.
GRANT EXECUTE ON FUNCTION prism_current_version(UUID, UUID) TO rantai_maintenance;
GRANT SELECT (object_key) ON TABLE chat_attachments TO rantai_maintenance;
