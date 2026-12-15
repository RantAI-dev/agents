-- What one user turn asked for, kept beside the stored question so a retry and a reload use the
-- same intent, attached Prisms, design system and focused Prism. Nullable on purpose: answer rows
-- and messages written before this migration keep NULL.

ALTER TABLE chat_messages
  ADD COLUMN IF NOT EXISTS request_context JSONB;

COMMENT ON COLUMN chat_messages.request_context IS
  'What a user turn asked for: prismIntent, attached prismRefs at shown versions, designSystemId, focusPrism.';
