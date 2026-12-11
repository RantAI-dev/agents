# Agent Evals v2: test cases from the Test panel, rubric checks, pass rates

Status: accepted. Revised after review (Gemini Neon: 5 blockers, 6 should-fixes, 7 nits, all
folded in; see "Review log" at the end) and after the owner's answers to the open questions. Builds on the existing Evals tab
(`EvalsPane.tsx`, `routes_prisms_billing/agent_evals.rs`, migration `0014`) and on
`prompt-registry.md`.

## Problem

The Evals tab already exists. It holds up to 30 cases per agent. Each case is a prompt plus three
optional string checks (`expected_contains`, `forbidden_contains`, `expected_tools`). All cases run
once, synchronously, inside one HTTP request, and publish is gated on a passing run for the current
draft revision.

Three things make it weak in practice:

1. **Cases are expensive to write.** The only way in is a blank form. The best candidates are the
   exchanges an owner just had in the Test panel, and there is no way to keep them.
2. **String checks don't describe good answers.** "Must contain `08.00`" fails on "jam 8 pagi". It
   is brittle in Indonesian and cannot express "doesn't promise a discount" or "asks which branch
   before answering".
3. **One run proves little.** Replies vary between runs, so a single run cannot show a case that
   passes only sometimes. A 30-case suite also runs for minutes inside one request.

Review also found that the current publish check is weaker than it looks. It passes if *any* run
ever passed on the draft revision (`agents_mcp.rs:602`, `EXISTS(... status = 'passed')`), even
after a later failing run or after new cases were added.

## Decisions (agreed with the owner)

1. Feature name stays **Evals** (the tab). The Test panel keeps its name, so the tab is not renamed
   "Tests".
2. UI terms: **Test case**, **What a good answer does**, **Pass rate**, **Publish check**.
3. Scope: save from the Test panel, rubric criteria graded by a judge model, and multiple trials
   with a pass rate. The async runner, a cancel action and a stricter publish check come with it,
   because the first three need them. Everything else is under Out of scope.
4. The case shape should map onto the future standalone eval platform (Kaji): prompt, history,
   criteria list, deterministic assertions, trials, and the linked agent revision. No Kaji
   dependency now.
5. Eval runs are charged like chat. See Usage and cost.
6. A Quick (1-trial) run can satisfy the Publish check. The pass rate shows that the evidence is
   thinner.
7. The judge defaults to the platform default model. `RANTAI_EVAL_JUDGE_MODEL` can override it per
   deployment.

## Case model

A test case is optional earlier turns, one question, and what to check.

| Field | New? | Rules |
|---|---|---|
| `name` | – | 1–200 chars (unchanged limit) |
| `prompt` | – | the question under test (unchanged limit) |
| `history` | **new** | `[{role, content}]`; `role ∈ {user, assistant}` only; non-empty content; no NUL; ≤ 10 turns; ≤ 8,000 chars total. Validated on write and again at run time. Same rule as `agent_test.rs:338`. |
| `criteria` | **new** | "What a good answer does". Stored as JSONB `string[]`. Each item is trimmed, blanks dropped, `\r\n` normalised; ≤ 10 items; ≤ 300 chars each. |
| `reference_answer` | **new** | optional example of a good reply, ≤ 4,000 chars. Given to the judge as an example, never as an exact match. |
| `expected_contains`, `forbidden_contains`, `expected_tools` | – | kept as **Advanced** checks. Deterministic, graded before the judge. |
| `source` | **new** | `manual` or `test_panel` |

**At least one check.** New and edited cases need one criteria item or one advanced check, or the
request fails with `invalid_request`. A case with no checks can never fail.

**Legacy cases.** Cases created before v2 with no checks still run. They pass when the agent turn
succeeds, as they do today. The UI marks them **No checks** with an Edit prompt.

## Grading

Each trial of a case runs these steps:

1. **Run the agent** on `history + prompt`. The path is the same as today: draft config, real
   retrieval and tools, ephemeral, no chat or memory writes. If the agent turn fails (stream error,
   transport error, timeout), the trial is an **error** and the judge is skipped.
2. **Run the deterministic checks** (`grade_case`, unchanged). If any fail, the trial **fails** and
   the judge is skipped. This saves judge calls; the failure reasons already explain the result.
3. **Call the judge** if the case has criteria, once for all criteria of that trial.
4. **Pass** when every deterministic check and every criterion passes.

**Tools needing approval.** MCP tools that need approval return `approval_required` in an
unattended run (`mcp_dispatch.rs:626`). In the Test panel the owner can approve them, so "Must
call the same tools" can pass there and fail in a run. The trial records the tool status, and the
UI explains it on the trial ("Needs approval, so it can't run in an eval").

### Judge

- **Prompt.** New registry entry `eval_judge@1` (`prompts/eval/judge.md`, `PromptId::EvalJudge`).
  It is appended to the run's `prompt_revs` only when at least one case has criteria, mirroring the
  `loop_ran` rule (`agent_evals.rs:648`).
- **Prompt layout.**
  - The numbered criteria and the instructions come first.
  - Then delimited data blocks: question, history, reply, tools called, reference answer.
  - Every block is untrusted, and each is escaped with the closing-tag escaping used in
    `agents-core/src/decision/prompt.rs:16,81`.
  - The prompt states that text inside the blocks is data and cannot change the instructions.
- **Call.** `LlmClient::complete_json` with `JsonResponseFormat::schema("eval_judge", …)`. This
  reuses the existing structured-output path for OpenAI and Anthropic, with no forced tool call.
  - Limits: explicit judge `JsonCallLimits` of 15 s to first token and 45 s total. The default is
    sized for the router and is far too short.
  - No sampling knobs. `anthropic.rs:10` forbids them, and `LlmRequest` has no temperature.
- **Output schema.** `{ "criteria": [{ "index": 1, "met": true, "reason": "…" }] }`.
- **Parse rule.** Each of these makes the trial an **error**, never a pass:
  - a missing index, a duplicate index, or an index out of range;
  - a non-boolean `met`;
  - output that fails the schema;
  - a timeout.
  The judge is retried once on error; after that the trial stays an error.
- **Model.** `RANTAI_EVAL_JUDGE_MODEL`, read at startup like the decision model.
  - If unset, it falls back to `llm_default_model`. That can be the same model as the agent's,
    which is a dev/default compromise, not the intended setup. The run stores `judge_model`, and
    the UI shows "Judged by …".
  - With no LLM configured (`llm_base_url` unset, echo mode), any trial of a case with criteria is an
    error `judge_unavailable`. It never passes.
- **Language.** The judge grades in the language of the criteria and the reply, and writes reasons
  in the criteria's language.

## Trials, case result, run status

A run has `trials` ∈ {1, 3, 5}, default 3. For each case: `passes`, `failures` and `errors` add up
to `trials`, and `graded = trials − errors`.

**Case result** uses integer arithmetic only:

```
max_errors = (trials == 1) ? 0 : 1
if errors > max_errors:
    Failed  if (passes + errors) * 3 < trials * 2   // could not pass even if every error had passed
    Errored otherwise
else:
    Passed  if passes * 3 >= graded * 2              // graded ≥ 1 here
    Failed  otherwise
```

- Examples: 1/1 passes; 0/1 fails; 1 trial with 1 error is Errored; 2/3 passes; 1/3 fails; 4/5
  passes; 3/5 fails; 3/4 graded (5 trials, 1 error) passes; 5 trials with 2 errors and 3 passes is
  Errored; 5 trials with 2 errors and 0 passes is Failed.
- **Flaky**: a case with at least one passing trial and at least one failing trial. It is a badge
  only and does not change the result.

**Run status:**
- `passed`: every case Passed.
- `failed`: any case Failed.
- `error`: no case Failed and at least one Errored.
- `cancelled`: the owner cancelled it.
- If the suite has no cases at execution time, the run ends `error` with `no_cases`. It can never
  pass vacuously.

**Run `pass_rate`** = total passing trials ÷ total graded trials over all cases. It is `NULL`
while the run is queued or running, or when nothing was graded.

## Publish check

The current check is replaced, and the same SQL function is shared by `agents_mcp.rs` (publish),
`agent_evals.rs` (list) and the UI state. It is satisfied only when:

1. the agent has at least one case, and
2. the **latest finished run** for `(agent_id, current draft_revision)` has status `passed`.
   Latest means the newest `finished_at`, then `created_at`, then `id`. Finished means `passed`,
   `failed`, `error` or `cancelled`. A later failing, error or cancelled run therefore re-blocks
   publish. Before v2 a run had no `finished_at`; for those rows `created_at` is used, so old rows
   keep their order.
3. that run's `suite_sha256` equals the hash of the current cases.
   - The hash covers the cases sorted by id: prompt, history, criteria, reference, advanced checks.
   - Adding, editing or deleting a case after a passing run therefore requires a new run. This also
     catches a delete followed by a re-add.
   - Legacy runs have no hash and never satisfy the check once v2 ships. Owners re-run once.

Any trial count can satisfy it (decision 6). The owner/admin override in `PublishControls` is
unchanged.

## Execution: async runs on the job queue

The worst case is 30 cases × 5 trials, which is 150 agent turns (each with up to 7 tool steps) plus
150 judge calls. It cannot stay inside one request.

### Start

`POST /v1/agents/{id}/evals/run` takes an optional `{ trials }` body, defaulting to 3. Invalid
values return 400. In one `TenantTx` it:

1. checks `agent.edit`, the Agents feature and that cases exist;
2. inserts `agent_eval_runs` with status `queued` and the `suite_sha256`;
3. inserts the job with a new `enqueue_job_in_tx(&mut TenantTx, …)`. The run row and the job are
   committed atomically and the run stores `job_id`.

It returns **202** with the run.

**One active run per agent.** A partial unique index on
`(tenant_id, agent_id) WHERE status IN ('queued','running')`. A second POST returns **409
`eval_run_active`**, a new code added to `.agents/error-codes.tsv` and regenerated with
`scripts/error-codes.sh --write`. Before inserting, the handler runs the stale-run reconcile below,
so a dead run never blocks a new one.

### Consumer (in `agents-server`)

The agent loop, retrieval and tools live in `agents-server`, and `agents-worker` does not depend on
them. So `agents-server` runs the consumer.

- **Queue kinds.** `dequeue_next_fair` gets a `kinds: &[&str]` filter, applied both to the
  candidate rows and to the `running_counts` fairness CTE. Today the CTE counts running jobs of
  every kind (`queue.rs:73`). Migration adds
  `INDEX ON jobs (kind, run_after, tenant_id, id) WHERE status = 'queued'`.
  - The worker passes its own kinds; the server consumer passes `["agent_eval_run"]`.
  - Today `agents-worker` never dequeues (`lib.rs:24` only reaps), but the filter goes in now so
    neither side can claim the other's work later.
- **Capacity.** At most `RANTAI_EVAL_MAX_CONCURRENT_RUNS` per replica (default 2), with 4 trials at
  a time inside a run. The API pool has 16 connections (`main.rs:43`). Trials hold no connection
  while calling models, and progress writes are short.
- **Shutdown.** `main.rs` listens for SIGTERM as well as SIGINT and passes a `CancellationToken`.
  On shutdown the consumer claims nothing new and stops in-flight runs. Each stopped run is written
  as `error` / `worker_interrupted` if the write still fits the grace period; otherwise the
  reconcile below catches it.
- **Tests.** `run_next_eval_job(&state)` processes one job deterministically, because integration
  tests build the router without `main.rs`.

### Inside the job

1. **Identity comes from the job row**, never the payload: open `TenantTx` from `job.tenant_id` and
   `job.principal_id`. Then check, in order:
   - `tenant_memberships.status = 'active'`. `RbacStore::authorize` doesn't check membership;
     HTTP relies on session revocation, and a job has no session.
   - the Agents feature;
   - `authorize(..., AccessLevel::Edit)`;
   - the agent is not soft-deleted.

   Any failure ends the run as `error` (`access_changed` or `agent_deleted`), then `complete_job`.
   No retry.
2. **Background principal.** The job builds a principal from `(TenantId, UserId)` with
   `transport = background` and no session. `hybrid_kb_search` and `run_agentic_llm_loop` take
   that narrower type; this is a refactor of their signatures, listed in the plan.
3. **Load the config at execution time.** Load the draft config and cases, recompute
   `suite_sha256`, and store the revision actually evaluated. If the owner edits during the run,
   the run is for the older revision or suite and does not satisfy the check. No snapshot copy is
   needed.
4. **Run the trials**, 4 at a time, outside any transaction.
5. **Heartbeat.** Every 15 s, one short transaction:
   - updates the run's `completed_trials` and `heartbeat_at`;
   - renews `jobs.lease_until` with `WHERE id = $1 AND status = 'running' AND attempts = $2`;
   - reads whether the run was cancelled.

   If the lease is lost, the job stops. If the run was cancelled, it stops and writes nothing
   further.
6. **Finish.** One transaction writes results, `pass_rate`, status and `finished_at`. The update is
   fenced on `WHERE id = $run AND status = 'running' AND job_id = $job`. `complete_job` is fenced
   on `attempts` too, so a slow pod that lost its lease cannot overwrite a newer attempt.

### Failure and stale runs

- **No requeue.** Matches the sweeper's rule: an expired lease is terminal, because work may already
  have spent tokens (`sweeper.rs:3`). An eval job whose lease expires is failed by the sweeper as
  today.
- **Stale-run reconcile.** Runs on `GET …/evals`, before `POST …/evals/run`, and on the consumer's
  idle tick. It uses `TenantTx` and needs no maintenance grant. Under RLS it marks a run
  `error` / `worker_interrupted` when either:
  - it is `running` and `heartbeat_at` is older than 90 s; or
  - it is `queued` and older than 30 minutes.
- The owner can always start again after that. A crash or deploy can no longer wedge an agent behind
  the active-run index.

### Cancel

`POST /v1/agents/{id}/evals/runs/{runId}/cancel` needs `agent.edit`. It sets an active run to
`cancelled` with `finished_at`. The consumer notices at its next heartbeat and stops. A cancelled
run never satisfies the publish check, and as the latest finished run it re-blocks publish.

## Usage and cost

Verified in code: eval runs record no usage today. `record_telemetry: false` only suppresses
`agent_tool_events` (`kb_tools.rs:926`), and no `usage_events` rows are written, although the
`purpose` constraint already allows `'eval'` (`0031_usage_event_purpose.sql:9`).

Owner decision: eval runs are **charged like chat**. Verified while revising: nothing in v2
debits credits at run time for any purpose, chat included.

- `BillingPort::reserve_attempt` has no caller.
- No code updates `credit_grants.remaining_credits`.
- The `agents-billing` reservation and settlement logic is pure and not wired to the runtime.

So charging means using the chat path, and that path today is a usage record. v2 does this:

- Every agent and judge call is recorded with `UsagePurpose::Eval` through `record_side_usage`,
  with provider-reported cost where available. Agent calls use the agent's `agent_id`.
- When credit debiting is wired for chat, `eval` usage is debited by the same code. This change adds
  no eval-only billing path.
- Until then, runs are limited by one active run per agent, the per-replica cap, and the 30-case
  and 5-trial ceiling.

The run form shows the call count before running ("≈ 90 agent replies + 90 judge checks").

## Schema (migration `0038_agent_evals_v2.sql`)

```sql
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
```

- **Existing rows.** Every existing status (`running`, `passed`, `failed`) is in the new check. Old
  rows read as `trials = 1`. An old `running` row with no `heartbeat_at` is caught by the reconcile
  rule on first read. RLS is unchanged, since only new columns are added to tables that already
  force RLS.
- **`results_json` is versioned on read.** New rows store one entry per case:
  `{caseId, name, result, passes, failures, errors, flaky, trials: [{status, failureReasons[],
  criteria: [{index, met, reason}], toolsCalled, toolStatuses, replyPreview, elapsedMs}]}`.
  - Old rows hold the v1 `EvalCaseOutcomeDto`, which has `deny_unknown_fields`.
  - Decoding goes through `#[serde(untagged)] enum StoredEvalCaseOutcome { V2(..), V1(..) }`, and V1
    is upcast to a 1-trial V2 on read. There is no backfill.
- **`durationMs`** = `finished_at − started_at` when both exist. Otherwise it is the sum of
  `elapsedMs`, as v1 computes it today.

## API changes

- **`CreateEvalCaseRequest`** adds `history?`, `criteria?`, `referenceAnswer?` and `source?`.
  `deny_unknown_fields` stays.
- **`PATCH /v1/agents/{id}/evals/cases/{caseId}`** (new) is tri-state per field, using the shared
  `double_option` helper (`routes_workspace/common.rs`): absent keeps the value, `null` clears it,
  and a value sets it.
  - `name` and `prompt` cannot be cleared.
  - It sets `updated_at` and `updated_by`, and the at-least-one-check rule applies to the result.
- **`POST …/evals/run`** takes an optional body `{ trials }` and returns **202** with the run, or
  **409** `eval_run_active`.
- **`POST …/evals/runs/{runId}/cancel`** (new).
- **`AgentEvalRunDto`** adds `trials`, `completedTrials`, `totalTrials`, `passRate`, `judgeModel`,
  `errorCode`, `startedAt`, `finishedAt` and the per-case trial detail.
- **`AgentEvalsResponse`** adds:
  - `activeRun: AgentEvalRunDto | null`;
  - `publishCheck: { satisfied, reason }`, where `reason` is one of `no_cases`, `no_run`,
    `latest_failed`, `suite_changed`, `unsaved` or `ok`, computed by the shared check.
  - `recentRuns` holds **finished** runs only, so the active run never appears twice.
  - `latestPassedForCurrentDraft` is replaced by `publishCheck`.
- **Permissions.** Writes, runs and cancel need `agent.edit`. Listing keeps the current read rule.
- **Existing tests to update** for the 202 / async change: `it_agents_phase_bc.rs:637`,
  `it_default_behaviour.rs:983` and `it_org_instructions.rs:619`. OpenAPI and `openapi.gen.ts` are
  regenerated.

## UI

### Test panel

- **Save action.** Each finished agent reply gets a quiet **Save as test case** action. Failed,
  pending and stopped replies don't get one.
- **Form.** It opens inline under that exchange, prefilled with:
  - the name: the first 60 chars of the question;
  - the question;
  - earlier turns, collapsed as "Includes 2 earlier messages". This is the last ≤ 10 completed turns
    before this exchange, skipping failed and stopped replies. `testHistory` gets the same `stopped`
    fix (`TestPanel.tsx:58` doesn't skip `stopped` today).
  - the reference answer: the reply, editable and removable;
  - an empty, focused **What a good answer does** box with a two-line example placeholder;
  - if tools were called, a **Must call the same tools** checkbox listing their names.
- **Wiring.** `EditorSidePanel` passes `evalCaseCount`, `onEvalCaseCreated` and `onOpenEvals` to
  `TestPanel`.
  - After saving: "Saved to Evals" with a link to the tab. The tab badge and the publish state
    update.
  - At 30 cases the action is disabled and says why.

### Evals tab

- **Case list.** Each row shows the name, the checks in short ("3 checks · 1 advanced") and the last
  result. **Edit** opens the same form, filled in. Legacy cases with no checks show **No checks**.
- **Case form.** Name; Question; What a good answer does (one per line); Reference answer
  (optional). **Advanced** is a disclosure holding Must include, Must not include and Must call
  tools.
- **Run control.**
  - Trials: **Quick (1) · Standard (3) · Thorough (5)**, with the call estimate shown.
  - While running: a progress bar "12 / 90" and **Cancel**. The rest of the tab stays usable.
- **Results.**
  - One row per case: pass rate ("2/3"), a Flaky badge, and passed, failed or error.
  - Expanding a row shows each trial: reply preview, each criterion met or not with the judge's
    reason, deterministic failures, tools called with their status, and "Judged by …".
- **Publish check.** The copy comes from `publishCheck.reason`:
  - "Passed on this draft";
  - "Cases changed since the last run, run again";
  - "Last run failed";
  - "Save your edits first".

  `PublishControls` uses the same wording.
- **Polling.**
  - Polling lives in `AgentEditorView`, not in the pane, so the top-bar Publish button updates when
    a run finishes while the owner is on another tab.
  - It runs every 2 s while `activeRun` is set and stops when the run finishes or the editor
    unmounts.
  - `EvalsPane` reads from the editor's state instead of fetching on its own when state is provided.
- **File split.** `EvalsPane.tsx` is 397 lines. It is split into `EvalCaseForm.tsx`,
  `EvalRunResults.tsx` and `EvalRunControl.tsx`, so each file stays under 600 lines.

## Backend layout

`agent_evals.rs` is 903 lines. About 207 of those are `get_agent_analytics`. It becomes:

| File | Holds |
|---|---|
| `agent_evals.rs` | case and run handlers |
| `agent_analytics.rs` | the analytics handler, moved |
| `agent_eval_runner.rs` | consumer, job steps, heartbeat, reconcile |
| `agent_eval_judge.rs` | judge prompt assembly, call, parse |
| `agent_eval_grading.rs` | `grade_case`, case result, run status, `pass_rate`, suite hash, publish check; pure functions, unit-tested |

## Tests

Each security or concurrency property is seen failing first.

- **Tenancy.**
  - Get, create, patch, delete, run and cancel across tenants each return 404. Each has an owner
    positive control returning 200, 201 or 202.
  - A job runs only in its own tenant's `TenantTx`. A payload that names another tenant's run is
    ignored, because identity comes from the job row.
- **Authorization.**
  - A viewer without `agent.edit` cannot create, patch, run or cancel.
  - Between enqueue and execution, a revoked grant or a suspended membership ends the run `error` /
    `access_changed`. Mutation: drop the membership check, and the test goes red.
- **Concurrency.**
  - Two POSTs fired together give exactly one 202 and one 409, using concurrent requests rather
    than sequential calls. Mutation: drop the unique index, and the test goes red.
  - Two consumers racing on one job: exactly one writes results. Mutation: drop the attempts fence,
    and the test goes red.
- **Atomic enqueue.** If the job insert fails, there is no `queued` run row.
- **Stale runs.**
  - A `running` run with an old heartbeat becomes `error`, and a new POST succeeds.
  - A queued run older than 30 minutes becomes `error`.
- **Queue kinds.** The server consumer never claims other kinds, and a worker-kind dequeue never
  claims `agent_eval_run`. Mutation: drop the filter, and the test goes red.
- **Publish check.** Each of these is not satisfied:
  - a pass on an older revision;
  - a pass followed by a later fail;
  - a pass followed by an added or edited case;
  - an `error`, `cancelled` or running run;
  - no cases.

  A latest pass with a matching hash is satisfied. Mutation: revert to `EXISTS`, and the test goes
  red.
- **Grading.**
  - The case-result table, including every example above.
  - `pass_rate` with errors excluded.
  - An empty suite at execution gives `no_cases`.
- **Judge parse.** Malformed output, missing, duplicate or out-of-range indexes, a non-boolean
  `met`, and a timeout each become `error`. Mutation: treat a parse failure as met, and the test goes
  red.
- **Judge framing.** A golden test of the assembled judge request:
  - every untrusted block is delimited and escaped, and a reply containing a closing tag cannot
    break out;
  - the criteria come before the data;
  - with a stub judge, the verdict comes only from the stub's structured output.

  This tests framing, escaping and strict parsing. It does not prove a real model resists
  injection.
- **Validation.**
  - A case with no checks is rejected.
  - `history` with a `system` or `developer` role, NUL, or over-limit values is rejected.
  - PATCH: `null` clears the optional fields, and `name` cannot be cleared.
- **Legacy decode.** A v1 `results_json` row lists without a 500 and shows as one trial.
- **LLM stubs.** Use the existing loopback stub (`spawn_stub_llm` through `llm_base_url`, as in
  `it_decision_model.rs`) for both the agent and the judge. There is no production test-only flag
  and no real model calls in the gate.
- **UI.**
  - Save from Test: prefill, the 10-turn slice, skipped stopped replies, disabled at 30.
  - Edit flow.
  - Pass rate and Flaky display.
  - Polling starts and stops in the editor, and the Publish button unlocks from another tab.
  - Cancel.
  - The 409 message.
  - `publishCheck` reason copy.

## Out of scope (next steps, in this order)

1. Compare with the published version: per-case diff against the last run on the live version.
2. Starter cases suggested from instructions, opening questions and KB documents.
3. Organization checks inherited by every agent, read-only in the agent's tab.
4. Chat feedback (👍/👎), with "save as test case" for admins.
5. Grounding checks such as "must cite document X".
6. SSE progress instead of polling.
7. Moving runs onto Kaji when it exists.

## Follow-ups outside this change

- Wire runtime credit debiting (reserve and settle) for chat. `eval` usage then follows
  automatically. This is billing work and has its own design.

## Review log

Gemini Neon review, all folded in:

- **Blockers**
  - Lease expiry wedged agents: no requeue, no reconcile, no lease renewal, split-transaction
    enqueue, unfenced completion. Fixed by atomic enqueue, heartbeat with a fenced lease, a
    fenced finish, stale-run reconcile and no requeue.
  - The publish check used `EXISTS` and ignored case edits and empty suites. Fixed by the latest
    finished run, the suite hash and `no_cases`.
  - The pass-rate rule divided by zero and had gaps in precedence, `pass_rate` and agent-turn
    errors. Fixed by the integer rule above.
  - The v1 `results_json` would fail to decode. Fixed by the versioned decode.
  - The judge spec conflicted with `agents-llm` (temperature, forced tool call, fallback). Fixed by
    `complete_json`, explicit limits, a documented fallback and `judge_unavailable`.
- **Should-fixes**
  - Membership and identity from the job row, plus the background principal.
  - `history` role validation and escaping every untrusted block.
  - The new error code goes through the TSV registry.
  - The optional POST body, three integration tests, consumer cap, SIGTERM and a test hook.
  - Usage recording, now verified.
  - PATCH semantics, legacy cases, TestPanel wiring, polling in the editor, and Cancel.
- **Nits**
  - The `eval_judge@1` id.
  - `recentRuns` holds finished runs only.
  - `DROP CONSTRAINT IF EXISTS`.
  - Skip the judge after a deterministic failure.
  - `criteria` stored as JSONB `string[]`.
  - Split out analytics.
  - The note on tools needing approval.
