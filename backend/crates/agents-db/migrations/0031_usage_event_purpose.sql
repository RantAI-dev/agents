-- Tags every usage row with the call that produced it, so side calls (router decisions, safety
-- checks, memory extraction, agent drafts, evals) stop hiding inside chat totals.
--
-- The default is deliberately `chat`: the existing chat insert in `chat_stream` names no purpose
-- and must keep writing identical rows. RLS, partitioning and grants are unchanged; the column
-- inherits the parent policy because it is added to the partitioned table itself.
ALTER TABLE usage_events
  ADD COLUMN purpose TEXT NOT NULL DEFAULT 'chat'
  CHECK (purpose IN ('chat', 'decision', 'guard', 'memory', 'draft', 'eval', 'agent_test'));
