-- `search_past_chats` reads chat_sessions.summary_text / summary_tsv. Until now both were appended
-- for every turn, so text sent with memory off, and text of refused turns, stayed findable. This
-- rebuilds them from the messages that may be remembered, for every session that holds one that may
-- not. Server code applies the same rule to new turns (`update_session_summary_index`).
--
-- FORCE ROW LEVEL SECURITY binds the owning `rantai_migrator` too, and the policies on these two
-- tables name only `rantai_app` and `rantai_maintenance`. Setting `app.tenant_id` per tenant (as
-- 0012 does) would therefore still match zero rows. Lifting FORCE lets the owner through for this
-- transaction only; row security itself stays on, so `rantai_app` is never unfiltered.
ALTER TABLE chat_sessions NO FORCE ROW LEVEL SECURITY;
ALTER TABLE chat_messages NO FORCE ROW LEVEL SECURITY;

-- A withdrawn answer takes its question out of memory as well. Older rows carry the tombstone but
-- not the mark on the question.
UPDATE chat_messages m
SET exclude_from_memory = true
FROM chat_messages a
WHERE a.tenant_id = m.tenant_id AND a.session_id = m.session_id AND a.seq = m.seq + 1
  AND a.role = 'assistant' AND a.status = 'retracted'
  AND m.role = 'user' AND NOT m.exclude_from_memory;

WITH affected AS (
  SELECT s.tenant_id, s.id,
         -- The client names a chat after its first message, so the title is only as public as that.
         COALESCE((
           SELECT f.status = 'active' AND NOT f.exclude_from_memory FROM chat_messages f
           WHERE f.tenant_id = s.tenant_id AND f.session_id = s.id AND f.role = 'user'
           ORDER BY f.seq LIMIT 1
         ), false) AS title_allowed,
         (
           SELECT left(string_agg(
                    left(regexp_replace(btrim(m.content #>> '{}'), '\s+', ' ', 'g'), 360),
                    ' | ' ORDER BY m.seq), 1800)
           FROM chat_messages m
           WHERE m.tenant_id = s.tenant_id AND m.session_id = s.id AND m.role = 'user'
             AND m.status = 'active' AND NOT m.exclude_from_memory
             AND btrim(m.content #>> '{}') <> ''
         ) AS summary
  FROM chat_sessions s
  WHERE NOT s.is_incognito
    AND EXISTS (
      SELECT 1 FROM chat_messages x
      WHERE x.tenant_id = s.tenant_id AND x.session_id = s.id AND x.exclude_from_memory
    )
)
UPDATE chat_sessions s
SET summary_text = a.summary,
    summary_tsv = CASE WHEN a.summary IS NOT NULL THEN
      to_tsvector('simple', CASE WHEN a.title_allowed THEN s.title ELSE '' END || ' ' || a.summary)
    END
FROM affected a
WHERE s.tenant_id = a.tenant_id AND s.id = a.id;

ALTER TABLE chat_sessions FORCE ROW LEVEL SECURITY;
ALTER TABLE chat_messages FORCE ROW LEVEL SECURITY;
