-- A chat run now has a row from the moment its question is accepted, can be named by the client and
-- can be stopped. No policy change: `chat_runs_isolation` and `chat_messages_isolation` are `FOR ALL`
-- and cover the new columns.

-- A client may choose the run id, so an id is only unique inside its chat. With the key on
-- (tenant_id, id), naming another person's run would fail and so reveal that it exists. Every lookup
-- already filters by the chat.
ALTER TABLE chat_runs DROP CONSTRAINT chat_runs_pkey;
ALTER TABLE chat_runs ADD CONSTRAINT chat_runs_pkey PRIMARY KEY (tenant_id, session_id, id);
-- The new key serves the same reads.
DROP INDEX idx_chat_runs_tenant_session;

ALTER TABLE chat_runs ADD COLUMN claimed_at TIMESTAMPTZ;
COMMENT ON COLUMN chat_runs.claimed_at IS
  'When the question for this run arrived. NULL on a cancelled row means Stop overtook the question, which may still claim the id once.';

ALTER TABLE chat_messages
  ADD COLUMN stopped TEXT CHECK (stopped IN ('checked', 'unchecked'));
COMMENT ON COLUMN chat_messages.stopped IS
  'Set on the last message of a turn its author stopped. unchecked: stopped before the topic and safety checks of the question had answered, so no later model call may read it.';

ALTER TABLE chat_sessions ADD COLUMN renamed_at TIMESTAMPTZ;
COMMENT ON COLUMN chat_sessions.renamed_at IS
  'When the person last named the chat. NULL means the title is the one the client sent when it created the chat, which may repeat a question that was never sent or may not be remembered.';
