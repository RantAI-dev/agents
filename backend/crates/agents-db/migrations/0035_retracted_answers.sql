-- The retained copy of a retracted answer (`docs/design/decision-engine.md` §4.3 step 4, §10
-- decision 3).
--
-- `AiPolicy.retracted_retention` decides how much of a withdrawn answer survives its retraction:
-- `none` (nothing), `hash` (a keyed digest that can prove which text was withdrawn) or `encrypted`
-- (the text itself, sealed). The tombstone in `chat_messages` stays empty in all three cases, so
-- this table is the only place a retracted answer can be read, and only through the audit route.
--
-- `content_hmac` is written in both retained modes: HMAC-SHA256 under a per-tenant key derived from
-- the server secret. A plain SHA-256 of a short answer is a lookup table away from the text, which
-- is why the digest is keyed and never bare.
--
-- `sealed_content` is present exactly when the tenant chose `encrypted`. The envelope's AAD binds
-- `(tenant_id, retracted_answers, message_id, sealed_content)`, so a ciphertext moved to another
-- tenant, message or column fails to open rather than decrypt.
--
-- A row expires 30 days after it is written. The read path refuses an expired row even before the
-- maintenance sweeper deletes it; the sweeper is the second line of defence, not the rule.
--
-- No UPDATE grant: a retained answer is written once, in the same transaction as its tombstone,
-- and is only ever read or purged. Incognito chats never write a row at all, whatever the policy
-- says — that rule lives in the write path because no policy value can override it.

CREATE TABLE retracted_answers (
  message_id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  reason_code TEXT NOT NULL CHECK (char_length(reason_code) BETWEEN 1 AND 64),
  retention TEXT NOT NULL CHECK (retention IN ('hash', 'encrypted')),
  -- 32 bytes: the full HMAC-SHA256 output, never truncated.
  content_hmac BYTEA NOT NULL CHECK (octet_length(content_hmac) = 32),
  sealed_content JSONB NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  -- Both defaults read the same transaction timestamp, so the window is exactly 30 days.
  expires_at TIMESTAMPTZ NOT NULL DEFAULT (now() + INTERVAL '30 days'),
  CONSTRAINT fk_retracted_answers_message
    FOREIGN KEY (tenant_id, message_id)
    REFERENCES chat_messages(tenant_id, id)
    ON DELETE CASCADE,
  CONSTRAINT chk_retracted_answers_sealed
    CHECK ((retention = 'encrypted') = (sealed_content IS NOT NULL)),
  CONSTRAINT chk_retracted_answers_window CHECK (expires_at > created_at)
);

-- The purge runs per tenant as `expires_at < now()` inside a tenant transaction; this is that
-- query's index, not a second one for the primary-key read path.
CREATE INDEX idx_retracted_answers_expiry ON retracted_answers (tenant_id, expires_at);

ALTER TABLE retracted_answers ENABLE ROW LEVEL SECURITY;
ALTER TABLE retracted_answers FORCE ROW LEVEL SECURITY;
CREATE POLICY retracted_answers_isolation ON retracted_answers
  USING (tenant_id = app_tenant_id())
  WITH CHECK (tenant_id = app_tenant_id());

-- INSERT before the first read, SELECT for the audit route, DELETE for the expiry sweeper. The
-- sweeper runs as `rantai_maintenance`, which the RLS policy still scopes to one tenant per
-- transaction. It needs SELECT as well as DELETE: PostgreSQL evaluates the policy's `USING` clause
-- for the rows a DELETE would touch, and that read is a table privilege in its own right.
GRANT SELECT, INSERT, DELETE ON TABLE retracted_answers TO rantai_app;
GRANT SELECT, DELETE ON TABLE retracted_answers TO rantai_maintenance;
