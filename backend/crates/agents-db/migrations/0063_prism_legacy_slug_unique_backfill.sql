-- Corrective migration for legacy colon-containing Prism binding/occurrence slugs.
-- Keeps 0062's applied checksum intact while guaranteeing collision-free normalization
-- even when both 12-char and 16-char hash candidates are already occupied in the same chat.

ALTER TABLE chat_prism_bindings DISABLE ROW LEVEL SECURITY;
ALTER TABLE chat_prism_occurrences DISABLE ROW LEVEL SECURITY;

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

ALTER TABLE chat_prism_bindings ENABLE ROW LEVEL SECURITY;
ALTER TABLE chat_prism_bindings FORCE ROW LEVEL SECURITY;
ALTER TABLE chat_prism_occurrences ENABLE ROW LEVEL SECURITY;
ALTER TABLE chat_prism_occurrences FORCE ROW LEVEL SECURITY;
