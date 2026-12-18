-- The Motion asset definer predicate reads chat_sessions to confirm a live chat owner. FORCE RLS
-- applies to the definer owner too, so give rantai_migrator a narrow SELECT policy for that read.

DROP POLICY IF EXISTS chat_sessions_motion_definer ON chat_sessions;
CREATE POLICY chat_sessions_motion_definer ON chat_sessions
  FOR SELECT TO rantai_migrator
  USING (true);
