-- Prompt provenance (`docs/design/prompt-registry.md` §3): which registry prompt revisions
-- produced an answer, nullable everywhere because some turns build no prompt at all
-- (refusals to a topic block, echo turns with no model). No rows are backfilled: history
-- stays as it was, and only turns from this release on carry a value.
--
-- - chat_runs.prompt_revs: space-separated `id@rev` tokens, e.g.
--   `platform_rules@1 default_style@1 just_chat@1 artifact_contract@1 art_direction@1 tool_loop@1`
--   (the tool-loop rev only when the agentic loop ran for the answer).
-- - decision_events.prompt_rev: the router prompt rev for the LLM engine, the
--   router-question revs for the decision-model engine.
-- - agent_eval_runs.prompt_revs: the revs that composed the evaluated prompt.
--
-- No policy or RLS change: the existing row-level policies already cover these columns, and
-- the grants on the tables are unchanged.

ALTER TABLE chat_runs ADD COLUMN prompt_revs TEXT;
ALTER TABLE decision_events ADD COLUMN prompt_rev TEXT;
ALTER TABLE agent_eval_runs ADD COLUMN prompt_revs TEXT;

COMMENT ON COLUMN chat_runs.prompt_revs IS
  'Space-separated registry prompt provenance tokens (id@rev) for the answer, NULL when no prompt answered (echo/refused).';
COMMENT ON COLUMN decision_events.prompt_rev IS
  'Router prompt provenance for this decision (decision_system@rev, or the decision_*_question@rev tokens), NULL when no decision prompt ran.';
COMMENT ON COLUMN agent_eval_runs.prompt_revs IS
  'Space-separated registry prompt provenance tokens (id@rev) that composed the evaluated prompt.';
