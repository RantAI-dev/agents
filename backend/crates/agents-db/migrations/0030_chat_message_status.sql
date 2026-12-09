-- Answer withdrawal and masking (design docs/design/decision-engine.md §4.3).
--
-- `status` is the tombstone marker a retracted assistant message carries: its `content` is stored
-- empty and `retraction_reason` is the stable policy code the client already saw in the `retract`
-- SSE frame. `superseded` is reserved for a later replacement feature; `active` is every row that
-- already exists, so the default needs no backfill.
--
-- No policy change: `chat_messages_isolation` (0007) is `FOR ALL` on the table and tests
-- `tenant_id` + the owning session, so it covers the two new columns without a new predicate.

ALTER TABLE chat_messages
  ADD COLUMN IF NOT EXISTS status TEXT NOT NULL DEFAULT 'active'
    CHECK (status IN ('active', 'retracted', 'superseded')),
  ADD COLUMN IF NOT EXISTS retraction_reason TEXT;
