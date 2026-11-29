-- RantAI Agents v2 — Chat Attachments (S3-backed multimodal files & hybrid PDF pages).
-- Enforces FORCE ROW LEVEL SECURITY and least-privilege grants to rantai_app.

CREATE TABLE IF NOT EXISTS chat_attachments (
  id UUID NOT NULL,
  tenant_id UUID NOT NULL REFERENCES tenants(id),
  user_id UUID NOT NULL REFERENCES users(id),
  chat_id UUID,
  filename TEXT NOT NULL,
  mime_type TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('image', 'pdf', 'document', 'text')),
  byte_size BIGINT NOT NULL CHECK (byte_size >= 0),
  sha256 TEXT NOT NULL,
  object_key TEXT NOT NULL,
  extracted_text TEXT NOT NULL DEFAULT '',
  page_count INTEGER NOT NULL DEFAULT 1 CHECK (page_count >= 1),
  visual_page_keys JSONB NOT NULL DEFAULT '[]'::jsonb,
  is_incognito BOOLEAN NOT NULL DEFAULT false,
  expires_at TIMESTAMPTZ,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, id)
);

CREATE INDEX IF NOT EXISTS idx_chat_attachments_user_created
  ON chat_attachments (tenant_id, user_id, created_at DESC);

ALTER TABLE chat_attachments ENABLE ROW LEVEL SECURITY;
ALTER TABLE chat_attachments FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS chat_attachments_isolation ON chat_attachments;
CREATE POLICY chat_attachments_isolation ON chat_attachments
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

ALTER TABLE chat_messages
  ADD COLUMN IF NOT EXISTS attachments JSONB NOT NULL DEFAULT '[]'::jsonb;

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE chat_attachments TO rantai_app;
