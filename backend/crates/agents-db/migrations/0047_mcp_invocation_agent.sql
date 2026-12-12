-- An approval outlives the answer that asked for it. These say for which agent it was asked, so a
-- server detached from that agent meanwhile is not called once someone approves.

ALTER TABLE mcp_invocations
  ADD COLUMN agent_id UUID,
  ADD COLUMN agent_detached_at TIMESTAMPTZ;
COMMENT ON COLUMN mcp_invocations.agent_id IS
  'The agent whose answer asked. NULL when no agent did (pipelines, the playground), and on rows older than this column.';
COMMENT ON COLUMN mcp_invocations.agent_detached_at IS
  'When this server had last been detached from the agent as the answer began; NULL for never. A different value now means it was detached since.';
