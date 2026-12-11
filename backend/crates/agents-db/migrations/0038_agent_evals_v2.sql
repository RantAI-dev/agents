-- Agent Evals v2: case history/criteria/reference/source, async multi-trial runs with a
-- suite hash and pass rate, one active run per agent, and a queued-by-kind job index.
-- The status constraint created inline by 0014 is named agent_eval_runs_status_check.

ALTER TABLE agent_eval_cases
  ADD COLUMN history JSONB NOT NULL DEFAULT '[]'::jsonb,
  ADD COLUMN criteria JSONB NOT NULL DEFAULT '[]'::jsonb,
  ADD COLUMN reference_answer TEXT,
  ADD COLUMN source TEXT NOT NULL DEFAULT 'manual' CHECK (source IN ('manual','test_panel')),
  ADD COLUMN updated_by UUID REFERENCES users(id);

ALTER TABLE agent_eval_runs DROP CONSTRAINT IF EXISTS agent_eval_runs_status_check;
ALTER TABLE agent_eval_runs
  ADD CONSTRAINT agent_eval_runs_status_check
    CHECK (status IN ('queued','running','passed','failed','error','cancelled')),
  ADD COLUMN trials SMALLINT NOT NULL DEFAULT 1 CHECK (trials IN (1,3,5)),
  ADD COLUMN completed_trials INTEGER NOT NULL DEFAULT 0,
  ADD COLUMN total_trials INTEGER NOT NULL DEFAULT 0,
  ADD COLUMN pass_rate REAL,
  ADD COLUMN suite_sha256 TEXT,
  ADD COLUMN judge_model TEXT,
  ADD COLUMN error_code TEXT,
  ADD COLUMN job_id UUID,
  ADD COLUMN started_at TIMESTAMPTZ,
  ADD COLUMN heartbeat_at TIMESTAMPTZ,
  ADD COLUMN finished_at TIMESTAMPTZ;

CREATE UNIQUE INDEX agent_eval_runs_one_active
  ON agent_eval_runs (tenant_id, agent_id) WHERE status IN ('queued','running');

CREATE INDEX jobs_queued_by_kind
  ON jobs (kind, run_after, tenant_id, id) WHERE status = 'queued';
