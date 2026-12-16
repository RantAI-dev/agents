-- Corrective backfill for 0061 under FORCE RLS, provenance-safe legacy AI origin
-- classification, legacy colon-scoped binding key normalization, and repair tracking columns.

ALTER TABLE chat_prism_occurrences
  ADD COLUMN IF NOT EXISTS actor_user_id UUID REFERENCES users(id),
  ADD COLUMN IF NOT EXISTS repaired_from_version INTEGER;

COMMENT ON COLUMN chat_prism_occurrences.actor_user_id IS
  'The user who owned the chat session that created this occurrence, so background repair can verify chat and Prism permissions under that actor.';
COMMENT ON COLUMN chat_prism_occurrences.repaired_from_version IS
  'The exact invalid version that automatic repair replaced when repair_status = ''repaired''.';

-- FORCE RLS applies even to the (non-BYPASSRLS) table owner `rantai_migrator`, so cross-tenant
-- backfills must temporarily disable RLS and re-enable + FORCE it before the migration completes
-- (same pattern as 0029).
ALTER TABLE prism_versions DISABLE ROW LEVEL SECURITY;
ALTER TABLE prisms DISABLE ROW LEVEL SECURITY;
ALTER TABLE chat_prism_occurrences DISABLE ROW LEVEL SECURITY;
ALTER TABLE chat_prism_bindings DISABLE ROW LEVEL SECURITY;
ALTER TABLE chat_sessions DISABLE ROW LEVEL SECURITY;

-- 1. Backfill occurrence actor_user_id from chat_sessions so collaborator-authored stranded
--    repairs can be recovered under the originating chat owner's RLS scope.
UPDATE chat_prism_occurrences o
SET actor_user_id = s.user_id
FROM chat_sessions s
WHERE s.tenant_id = o.tenant_id
  AND s.id = o.chat_id
  AND o.actor_user_id IS NULL;

-- 2. Backfill repaired_from_version for any already-repaired occurrences (automatic repair always
--    writes head + 1 for the invalid head version it replaced).
UPDATE chat_prism_occurrences
SET repaired_from_version = version - 1
WHERE repair_status = 'repaired'
  AND repaired_from_version IS NULL
  AND version > 1;

-- 3. Provenance-safe backfill of legacy AI versions:
--    - NEVER touch rows with saved_by_person = true (even if an equal-body AI answer later pointed
--      an occurrence at that version).
--    - NEVER touch pre-0055 manual versions that have saved_by_person = false and NO saved
--      chat_prism_occurrences row.
--    - ONLY mark origin = 'ai' when saved_by_person = false AND a saved occurrence exists.
UPDATE prism_versions v
SET origin = 'ai'
WHERE v.origin = 'person'
  AND NOT v.saved_by_person
  AND EXISTS (
    SELECT 1
    FROM chat_prism_occurrences o
    WHERE o.tenant_id = v.tenant_id
      AND o.prism_id = v.prism_id
      AND o.version = v.version
      AND o.outcome = 'saved'
  );

-- 4. Queue historical renderable AI versions that were never validated or hit an unavailable
--    checker so the durable worker validates them before publishing.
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

-- 5. Normalize legacy colon-containing binding keys (`slug`) in chat_prism_bindings and
--    chat_prism_occurrences to parser-compatible, slugify-invariant keys (`^[a-z0-9-]+$`, <= 64).
--    Allocate deterministically per (tenant_id, chat_id, old_slug) while checking existing
--    bindings, occurrences, and already-allocated keys in the same chat, retrying until unique.
DO $$
DECLARE
  rec RECORD;
  v_prefix TEXT;
  v_hash TEXT;
  v_candidate TEXT;
  v_counter INTEGER;
  v_suffix TEXT;
BEGIN
  DROP TABLE IF EXISTS _legacy_slug_map;
  CREATE TEMP TABLE _legacy_slug_map (
    tenant_id UUID NOT NULL,
    chat_id UUID NOT NULL,
    old_slug TEXT NOT NULL,
    new_slug TEXT NOT NULL,
    PRIMARY KEY (tenant_id, chat_id, old_slug),
    UNIQUE (tenant_id, chat_id, new_slug)
  ) ON COMMIT DROP;

  FOR rec IN
    SELECT DISTINCT tenant_id, chat_id, slug AS old_slug
    FROM (
      SELECT tenant_id, chat_id, slug FROM chat_prism_bindings WHERE slug LIKE '%:%'
      UNION
      SELECT tenant_id, chat_id, slug FROM chat_prism_occurrences WHERE slug LIKE '%:%'
    ) s
    ORDER BY tenant_id, chat_id, old_slug
  LOOP
    v_prefix := COALESCE(
      NULLIF(
        btrim(
          left(
            btrim(regexp_replace(lower(split_part(rec.old_slug, ':', 1)), '[^a-z0-9]+', '-', 'g'), '-'),
            47
          ),
          '-'
        ),
        ''
      ),
      'artifact'
    );
    v_hash := md5(rec.chat_id::text || ':' || rec.old_slug);
    v_counter := 0;

    LOOP
      IF v_counter = 0 THEN
        v_candidate := v_prefix || '-' || substr(v_hash, 1, 12);
      ELSIF v_counter = 1 THEN
        v_candidate := v_prefix || '-' || substr(v_hash, 1, 16);
      ELSE
        v_suffix := substr(v_hash, 1, 12) || '-' || v_counter::text;
        v_candidate := COALESCE(
          NULLIF(btrim(left(v_prefix, 64 - 1 - length(v_suffix)), '-'), ''),
          'artifact'
        ) || '-' || v_suffix;
      END IF;

      IF NOT EXISTS (
        SELECT 1 FROM chat_prism_bindings e
        WHERE e.tenant_id = rec.tenant_id
          AND e.chat_id = rec.chat_id
          AND e.slug = v_candidate
      ) AND NOT EXISTS (
        SELECT 1 FROM chat_prism_occurrences e
        WHERE e.tenant_id = rec.tenant_id
          AND e.chat_id = rec.chat_id
          AND e.slug = v_candidate
      ) AND NOT EXISTS (
        SELECT 1 FROM _legacy_slug_map m
        WHERE m.tenant_id = rec.tenant_id
          AND m.chat_id = rec.chat_id
          AND m.new_slug = v_candidate
      ) THEN
        INSERT INTO _legacy_slug_map (tenant_id, chat_id, old_slug, new_slug)
        VALUES (rec.tenant_id, rec.chat_id, rec.old_slug, v_candidate);
        EXIT;
      END IF;

      v_counter := v_counter + 1;
    END LOOP;
  END LOOP;

  UPDATE chat_prism_bindings b
  SET slug = m.new_slug
  FROM _legacy_slug_map m
  WHERE b.tenant_id = m.tenant_id
    AND b.chat_id = m.chat_id
    AND b.slug = m.old_slug;

  UPDATE chat_prism_occurrences o
  SET slug = m.new_slug
  FROM _legacy_slug_map m
  WHERE o.tenant_id = m.tenant_id
    AND o.chat_id = m.chat_id
    AND o.slug = m.old_slug;
END $$;

-- ALWAYS re-enable + FORCE ROW LEVEL SECURITY on every touched table.
ALTER TABLE prism_versions ENABLE ROW LEVEL SECURITY;
ALTER TABLE prism_versions FORCE ROW LEVEL SECURITY;
ALTER TABLE prisms ENABLE ROW LEVEL SECURITY;
ALTER TABLE prisms FORCE ROW LEVEL SECURITY;
ALTER TABLE chat_prism_occurrences ENABLE ROW LEVEL SECURITY;
ALTER TABLE chat_prism_occurrences FORCE ROW LEVEL SECURITY;
ALTER TABLE chat_prism_bindings ENABLE ROW LEVEL SECURITY;
ALTER TABLE chat_prism_bindings FORCE ROW LEVEL SECURITY;
ALTER TABLE chat_sessions ENABLE ROW LEVEL SECURITY;
ALTER TABLE chat_sessions FORCE ROW LEVEL SECURITY;
