-- Detaching an MCP server from an agent must reach live chats at once, like every other profile
-- change. A published version is immutable and may still list that server's tools from before the
-- profile existed, so deleting the profile row handed those tools back. The row now stays as a
-- marker until the next published version, which records what its publisher chose.
-- (0042 belongs to a change developed alongside this one.)

ALTER TABLE agent_mcp_profiles
  ADD COLUMN IF NOT EXISTS detached_at TIMESTAMPTZ;

ALTER TABLE agent_mcp_profiles
  DROP CONSTRAINT IF EXISTS agent_mcp_profiles_detached_is_off;
ALTER TABLE agent_mcp_profiles
  ADD CONSTRAINT agent_mcp_profiles_detached_is_off
  CHECK (detached_at IS NULL OR NOT is_enabled);
