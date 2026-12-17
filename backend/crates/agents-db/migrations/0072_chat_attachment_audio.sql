-- Audio beds are admitted through the existing chat attachment upload route (`/v1/files`).
-- The API only sniffs container headers; rendering normalizes audio inside the isolated render child.

ALTER TABLE chat_attachments
  DROP CONSTRAINT IF EXISTS chat_attachments_kind_check;
ALTER TABLE chat_attachments
  ADD CONSTRAINT chat_attachments_kind_check
  CHECK (kind IN ('image', 'pdf', 'document', 'text', 'audio'));

CREATE INDEX IF NOT EXISTS idx_chat_attachments_user_kind_id
  ON chat_attachments (tenant_id, user_id, kind, id DESC);
