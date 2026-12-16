-- Motion Prism kind (`motion`): widen the kind checks and keep renderable AI versions gated on
-- their build check in `prism_current_version` (0061).

ALTER TABLE prisms DROP CONSTRAINT IF EXISTS prisms_kind_check;
ALTER TABLE prisms ADD CONSTRAINT prisms_kind_check
  CHECK (kind IN ('html', 'react', 'markdown', 'mermaid', 'svg', 'deck', 'code', 'motion'));

ALTER TABLE chat_prism_bindings DROP CONSTRAINT IF EXISTS chat_prism_bindings_kind_check;
ALTER TABLE chat_prism_bindings ADD CONSTRAINT chat_prism_bindings_kind_check
  CHECK (kind IN ('html', 'react', 'markdown', 'mermaid', 'svg', 'deck', 'code', 'motion'));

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
           AND p.kind NOT IN ('html', 'react', 'deck', 'svg', 'mermaid', 'motion')
           AND (v.validation_status = 'unchecked' OR v.validation_status IS NULL))
  )
  FROM prism_versions v
  JOIN prisms p
    ON p.tenant_id = v.tenant_id AND p.id = v.prism_id
  WHERE v.tenant_id = p_tenant_id AND v.prism_id = p_prism_id
$$;

REVOKE EXECUTE ON FUNCTION prism_current_version(UUID, UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION prism_current_version(UUID, UUID) TO rantai_app;
