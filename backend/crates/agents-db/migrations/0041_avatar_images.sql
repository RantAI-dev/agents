-- Avatar images for user profiles and agents (`/v1/me/avatar`, `/v1/agents/{id}/avatar`).
-- All additive; the new table is tenant-scoped with forced RLS, same grants style as 0040.
-- A profile photo is per workspace: the subject is the (tenant, user) membership, not the
-- global user row, so one person can have a different photo in each tenant they belong to.

-- ---------------------------------------------------------------------------
-- avatar_images — one current image per user membership or per agent
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS avatar_images (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  user_id UUID NULL,
  agent_id UUID NULL,
  mime_type TEXT NOT NULL CHECK (mime_type IN ('image/png', 'image/jpeg', 'image/webp')),
  byte_size BIGINT NOT NULL CHECK (byte_size > 0 AND byte_size <= 524288),
  -- Reads and cleanup trust the key, so a row can only ever name its own object.
  object_key TEXT NOT NULL CONSTRAINT ck_avatar_images_own_object
    CHECK (object_key = 'tenants/' || tenant_id::text || '/avatars/' || id::text),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT ck_avatar_images_exactly_one_subject
    CHECK ((user_id IS NULL) <> (agent_id IS NULL)),
  CONSTRAINT fk_avatar_images_agent
    FOREIGN KEY (tenant_id, agent_id)
    REFERENCES agents(tenant_id, id)
    ON DELETE CASCADE,
  CONSTRAINT fk_avatar_images_membership
    FOREIGN KEY (tenant_id, user_id)
    REFERENCES tenant_memberships(tenant_id, user_id)
    ON DELETE CASCADE
);

-- At most one current photo per subject; every upload replaces the row via delete + insert.
CREATE UNIQUE INDEX IF NOT EXISTS uq_avatar_images_user
  ON avatar_images (tenant_id, user_id) WHERE user_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS uq_avatar_images_agent
  ON avatar_images (tenant_id, agent_id) WHERE agent_id IS NOT NULL;

ALTER TABLE avatar_images ENABLE ROW LEVEL SECURITY;
ALTER TABLE avatar_images FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS avatar_images_isolation ON avatar_images;
CREATE POLICY avatar_images_isolation ON avatar_images
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- No UPDATE grant: a replacement deletes the old row and inserts a new id, so a published
-- avatar URL never changes content underneath a reader.
GRANT SELECT, INSERT, DELETE ON TABLE avatar_images TO rantai_app;
