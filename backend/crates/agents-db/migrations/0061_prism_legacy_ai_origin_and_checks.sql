-- Backfill legacy AI-made Prism versions that migration 0059 defaulted to `origin = 'person'`,
-- re-queue unvalidated renderable AI versions for the durable check worker, and tighten
-- `prism_current_version` so renderable AI versions only publish after passing validation (`ok`).

-- 1. Identify historical AI versions using stored provenance (chat_prism_occurrences or
--    saved_by_person = false) while keeping genuinely manual person saves as `origin = 'person'`.
UPDATE prism_versions v
SET origin = 'ai'
WHERE v.origin = 'person'
  AND (
    NOT v.saved_by_person
    OR EXISTS (
      SELECT 1
      FROM chat_prism_occurrences o
      WHERE o.tenant_id = v.tenant_id
        AND o.prism_id = v.prism_id
        AND o.version = v.version
        AND o.outcome = 'saved'
    )
  );

-- 2. Queue historical renderable AI versions that were never validated or failed due to an
--    unavailable checker so the durable worker validates them.
UPDATE prism_versions v
SET validation_status = 'pending',
    validation_checked_at = NULL
FROM prisms p
WHERE p.tenant_id = v.tenant_id
  AND p.id = v.prism_id
  AND p.deleted_at IS NULL
  AND p.kind IN ('html', 'react', 'deck', 'svg', 'mermaid')
  AND v.origin = 'ai'
  AND (
    v.validation_status IN ('unchecked', 'unavailable')
    OR v.validation_status IS NULL
  );

-- 3. Tighten `prism_current_version`:
--    - `validation_status = 'ok'` always publishes.
--    - `origin = 'person'` publishes when saved_by_person, unchecked, unavailable, or NULL.
--    - `origin = 'ai'` publishes `unchecked` / NULL ONLY for non-renderable kinds (`markdown`,
--      `code`); renderable AI kinds (`html`, `react`, `deck`, `svg`, `mermaid`) require `'ok'`.
CREATE OR REPLACE FUNCTION prism_current_version(p_tenant_id UUID, p_prism_id UUID)
RETURNS INTEGER
LANGUAGE sql
STABLE
SET search_path = public, pg_temp
AS $$
  SELECT max(v.version) FILTER (
    WHERE v.validation_status = 'ok'
       OR (v.origin = 'person' AND (
            v.saved_by_person
            OR v.validation_status IN ('unchecked', 'unavailable')
            OR v.validation_status IS NULL
          ))
       OR (v.origin = 'ai'
           AND p.kind NOT IN ('html', 'react', 'deck', 'svg', 'mermaid')
           AND (v.validation_status = 'unchecked' OR v.validation_status IS NULL))
  )
  FROM prism_versions v
  JOIN prisms p
    ON p.tenant_id = v.tenant_id AND p.id = v.prism_id
  WHERE v.tenant_id = p_tenant_id AND v.prism_id = p_prism_id
$$;

REVOKE EXECUTE ON FUNCTION prism_current_version(UUID, UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION prism_current_version(UUID, UUID) TO rantai_app;
