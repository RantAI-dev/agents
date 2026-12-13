-- Which feed a document came from, and which object store was registered first.
--
-- All additive. No default is volatile, so no existing row is rewritten, and no index is built on an
-- existing table.

-- ---------------------------------------------------------------------------
-- Documents of a feed
-- ---------------------------------------------------------------------------

-- The connector that pushed the document; NULL for one that a person added. A push may replace the
-- failed try of its own item and nothing else. Rows from before this column say NULL too, because
-- nothing tells them apart from a person's, so they are never replaced. No foreign key: a document
-- outlives its connector, whose id is never used again.
ALTER TABLE kb_documents ADD COLUMN feed_connector_id UUID;

-- ---------------------------------------------------------------------------
-- Keys queued while the first store was being registered
-- ---------------------------------------------------------------------------

-- `adopt_object_deletions` runs once, when the first store is registered, and does not see a key
-- whose transaction commits after that. Such a key belongs to the first store as well, also when
-- another one has been registered since, so the first id is kept.
ALTER TABLE object_store_identities ADD COLUMN first_store_id UUID;

-- A row that was changed has had another store before, and which one is not known any more.
UPDATE object_store_identities SET first_store_id = store_id WHERE updated_at = created_at;

CREATE FUNCTION keep_first_object_store() RETURNS TRIGGER
LANGUAGE plpgsql
SET search_path = public, pg_temp
AS $$
BEGIN
  IF TG_OP = 'INSERT' THEN
    NEW.first_store_id := NEW.store_id;
  ELSE
    NEW.first_store_id := OLD.first_store_id;
  END IF;
  RETURN NEW;
END;
$$;

REVOKE EXECUTE ON FUNCTION keep_first_object_store() FROM PUBLIC;

CREATE TRIGGER trg_object_store_identities_first
  BEFORE INSERT OR UPDATE ON object_store_identities
  FOR EACH ROW EXECUTE FUNCTION keep_first_object_store();

-- The worker changes one tenant's rows at a time and may not set `store_id`. This function gives the
-- keys of every tenant the one id they can have.
CREATE FUNCTION adopt_late_object_deletions() RETURNS VOID
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  UPDATE public.object_deletions AS d SET store_id = i.first_store_id
  FROM public.object_store_identities AS i
  WHERE d.store_id IS NULL AND i.first_store_id IS NOT NULL
$$;

REVOKE EXECUTE ON FUNCTION adopt_late_object_deletions() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION adopt_late_object_deletions() TO rantai_maintenance;
