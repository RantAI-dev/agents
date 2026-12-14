-- How an assistant answer ended, so a reload does not dress a failed or cut-off partial up as a
-- finished answer. `stopped` (0044) already marks a turn its author stopped, so it is not repeated
-- here. NULL reads as unknown: rows written before this column count as completed, which is what
-- they were taken for until now.
ALTER TABLE chat_messages
  ADD COLUMN finish_outcome TEXT CHECK (finish_outcome IN ('completed', 'failed', 'truncated'));
COMMENT ON COLUMN chat_messages.finish_outcome IS
  'How the assistant answer ended: completed, failed, or truncated at the model output limit. NULL on user rows, on retracted and stopped answers, and on rows older than this column (read as completed).';
