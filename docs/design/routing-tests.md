# Routing tests, and the routing fixes they depend on

Status: accepted, 2026-12-12. Reviewed by Astra 6.3 (see Review log). Builds on `decision-engine.md` (§3, §5.1) and reuses the job
machinery from `agent-evals-v2.md`.

## Problem

Auto picks an agent for each message, but an admin cannot see whether it picks well, and cannot tell
whether an edit made it better or worse. The question that started this was "should admins be able to
write a system prompt for the router?". The answer is no:

- The language-model engine decides routing, topic policy and injection in one call, so tenant text
  at system level could weaken the policy half.
- The decision-model engine has no system prompt, so the setting would do nothing there.

Both engines do read the same agent card (`card_text`, `agents-core/src/decision/prompt.rs`). Better
cards are the lever, and a test set is how anyone knows a card got better.

Reading the code also found gaps that make routing worse today, or make the admin page untrue:

1. **"Both answer" does not exist.** `AiPolicyRouting.tsx` says two agents answer side by side and
   credits are used twice. The server runs only the primary (`routes_workspace/decision.rs`,
   `STEP_TIE`), yet `decision_events.agent_ids` records both as answering.
2. **The decision model is read on the wrong scale.** Its option probabilities sum to 1 over all agents
   plus `default`, but `route.rs` compares them with an absolute floor of 0.5. Two overlapping
   agents at 0.45 and 0.40, with `default` at 0.15, both miss the floor, so the default assistant
   answers even though the model put 85% on a specialist. For the same reason a tie needs an exact
   50/50 split.
3. **Corrections are lost.** "Switch" pins the chat (`pin_agent`), and nothing records that the
   route was wrong.
4. **The card hides what an agent knows.** The router sees "2 knowledge bases", never their names.
5. **The nightly "auto route" scenarios test the lexical prefilter**, not an engine, and their
   names say otherwise.

## Scope

In: the fixes below, "Try a message", saved routing tests, and test runs on either engine.

Out, for later and only if the baseline shows a need: drafting cards automatically, overlap warnings,
suggestions from corrections, an embedding prefilter, negative examples, fixed rules ("payslip → HR"),
and tests with earlier turns. Not planned: a router system prompt or free-text routing notes.

## Fixes

### F1. Ties: one agent answers

`TieAction` becomes `default_agent | higher_confidence`, default `higher_confidence`. `both` stays
readable as a serde alias of `higher_confidence`, so stored policies and older clients keep working.
It is never written back by itself; stored documents are not migrated. `STEP_TIE` and two-entry
`answering_agents` go. The `route` frame keeps `alternate_agent_id` (always null) for compatibility.

**Accepted behaviour change:** under `both`, two agents that can both write went to the default
assistant. That rule existed so two writers never ran together. Only one agent runs, so the more
confident one now answers. `decision-engine.md` §3.5 gets a note that side-by-side is not built.

### F2. Rescue two close specialists on the decision model

Raw probabilities, the 0.5 floor and the switch threshold stay as they are. One narrow rule is added
for the case in gap 2. When the top choice misses the floor, the turn is treated as a **tie** between
the top two (and the tenant's tie setting applies) only if all of these hold:

- the answer came from the decision model with a complete distribution (every offered option has a
  value and they sum to 0.98–1.02);
- the chat has no current agent, so stickiness cannot be affected;
- the top two are both agents and neither is the default agent;
- together they hold at least 0.80;
- each beats abstention, which is `p(default option) + p(default agent's card)`, because the default
  agent is currently offered both ways;
- their gap is within the tie margin.

`RouteRanking` gains `abstain: Option<f64>`, set only for a complete distribution. The language model
never sets it, so its behaviour cannot change. Anything else keeps today's result.

0.45 / 0.40 / 0.15 is rescued. Seven agents at 0.14, or 0.40 against 0.60 of combined abstention,
still go to the default assistant. F2 is its own commit and ships only if the benchmark supports it.
An earlier draft rescaled confidence to `p/(p + p(default))`; review showed that it turns weak
evidence into certainty when `default` is near zero.

### F3. Record switches

Table `routing_feedback`: tenant, id, `decision_id` (unique), `session_id`, `from_agent_id`,
`to_agent_id`, `created_at`. Ids only; it cascades with the session and has the same lifecycle as
`decision_events`.

Live replies have a browser-only id, so the client cannot name the stored message. Instead
`PinAgentRequest` gains optional `correctsLatest: bool`, and the web app sends true only when the
switch is on the newest reply. The server then finds the newest active assistant message of that
session itself. It inserts a row only if the session is the caller's, was `auto`, is not incognito,
and that message has a `decision_id`, a `route_step` other than `named`, and a different agent. The
insert is part of the pin transaction; when the conditions do not hold, the pin still succeeds.
A switch on an older reply records nothing. Nothing reads the table yet; later suggestions will, and
must treat a switch as weak evidence because people also switch for taste.

### F4. Knowledge-base names on the card

`capabilities_line` lists up to 3 names ("knowledge: HR Policies, Travel (+2 more)"), sorted, each
folded to one line and cut to 60 characters. **Only knowledge bases the chatting person may read are
named**; the rest are only counted. The prefilter reads them too, since it already reads
`capabilities`.

### F5. Honest nightly names

Rename the `auto_route_*` scenarios to `lexical_*`. No behaviour change.

### F6. Finish a job and its run together

Found in review: `agent_eval_runner.rs` commits a run's result first and checks the job's `attempts`
after, so a consumer that paused past its lease can still publish. Both job kinds use one finish
helper that, in a single tenant transaction, locks the job row, checks tenant, job id, `attempts`,
`running` and an unexpired lease, updates the run while it is still active, and completes the job. If
any check fails, nothing is written. `renew_job_lease` also refuses an already expired lease.

## Try a message and saved tests

### Semantics

A test asks: *for a new Auto chat, which agent answers this message?* It calls the **same function**
as chat, not a copy: `route_turn` is split into a read half (session, policy, pool) and a shared
evaluation half (L0 scan, engine with the configured budget and failover, safety check in parallel,
verdict, `resolve_route`). The test path supplies no history and no current agent, forces Auto on (so
an admin can test before enabling it), and turns `compare` off. It generates no answer, and writes no
chat, message or `decision_events` row. The usage purpose is a parameter: tests record `eval`, so they
do not distort routing cost.

**Pool.** The same `candidate_pool`, for **the person running the test**. It never reveals an agent or
a knowledge-base name they could not already use. The page says "Tests use the agents you can use".

**Outcome of one test:**

| Outcome | When |
|---|---|
| `passed` | the routed agent is the expected one |
| `wrong_agent` | another agent, or the default assistant, was picked |
| `blocked` | L0, the topic policy or the safety model refuses the message |
| `no_answer` | no engine gave a route. Never a pass, even if the fallback matches. A well-formed answer saying no agent fits is an answer: it routes to the default assistant |
| `unavailable` | the expected agent is not in the runner's pool before the prefilter. No model call is made |

Each result also stores the picked agent, confidence, runner-up and its confidence, the engine and
model that answered, latency, and `shortlisted` (whether the expected agent survived the prefilter).

Pass rate = passed ÷ every test except `unavailable`, so a router that stops answering scores worse,
not better. It is null when nothing could run. Two runs are compared only when the suite hash, engine
and model all match.

### API (all need the same permission as changing AI policy, `can_change_ai_policy`)

- `POST /v1/admin/routing/try` `{message, engine?}` → one result without an expectation. Synchronous.
  At most 2 in flight per tenant, else 429 with an existing error code.
- `GET /v1/admin/routing/tests` → cases and the latest finished result of each.
- `POST /v1/admin/routing/tests` `{messages: string[1..50], expected}` → created cases. `expected` is
  `{kind: "default"}` or `{kind: "agent", agentId}`. Naming the default agent stores `default`.
- `PATCH` and `DELETE /v1/admin/routing/tests/{id}`.
- `POST /v1/admin/routing/runs` `{engine?}` → 202. One active run per tenant, else 409
  `routing_run_active`. No cases → 400.
- `GET /v1/admin/routing/runs` (latest 20, no results), `GET …/runs/{id}` (with results),
  `POST …/runs/{id}/cancel`.

`engine` overrides the workspace's engine for that call only, so an admin can compare the two before
switching. An engine this deployment cannot run → 400. With an override there is **no failover**:
the point is to measure that engine.

**Agent names** are resolved when read, and only for agents the reader may use; otherwise the field is
null and the UI says "An agent you can't open".

Limits: 200 cases per tenant, enforced under a per-tenant advisory lock; message 1–2,000 characters, no NUL; a duplicate message is rejected,
case-insensitively after trimming.

### Data

- `routing_test_cases`: tenant, id, `message`, `expected_kind ('agent','default')`,
  `expected_agent_id` (FK, `SET NULL` on hard delete, so kind `agent` with null reads as
  `unavailable`), created/updated by and at. The message is **masked by the workspace's L0 policy
  before it is stored**; a message L0 blocks is stored only as its masked form.
- `routing_test_runs`: tenant, id, status, engine requested, `policy_version`, `suite_sha256`,
  counters, `pass_rate`, `results` JSONB (case ids, agent ids and numbers, **no message text and no
  names**), `error_code`, `job_id`, `heartbeat_at`, timestamps, `created_by`. Partial unique index for
  the active run. Only the newest 20 finished runs per tenant are kept.
- Deleting a test removes the only copy of its text. A case deleted during a run is skipped by the
  final write. `created_by`/`updated_by` follow the existing user-erasure path.
- All tables: RLS enabled and forced, `USING` and `WITH CHECK`, composite tenant keys.

### Runs

New job kind `routing_test_run`, claimed by the existing eval consumer within the same concurrency
cap, with the same lease, heartbeat, finish (F6), cancel and stale-run rules. Shared parts of
`agent_eval_runner.rs` are extracted, not copied. 4 cases in flight. Active membership and permission
are checked again at run time. The pool's cards are read once per run; the prefilter runs per message.

## UI (Admin → AI policy → Routing)

A second card under Agent routing, "Test routing":

1. **Try a message.** One field and a button. The result reads "HR assistant answers · 82%", with the
   runner-up below. Then "Should be:" with an agent picker set to the picked agent, and **Save as
   test**. Correcting the router and saving a test are the same action.
2. **Tests.** Grouped by expected agent, each with its last result. "Add several" takes one message
   per line for one agent. Run tests, progress and Cancel follow the Evals tab.
3. **After a run.** Pass rate and change since the previous run on the same engine, then "Often mixed
   up": pairs such as "HR assistant → Just Chat, 4 messages", with a link to edit the expected agent.
   A failure whose expected agent was not shortlisted says so.

The tie setting shows two options: More confident, Default agent.

## Benchmark for F2

A fixture checked in with the eval crate: 14 agents (so the prefilter runs), some overlapping (HR
policy vs leave approval, billing vs sales), and about 80 messages in Indonesian, English and mixed,
including about 15 that no agent should take. The lead writes it, seeds it on the dev workspace, and
runs it on both engines before and after F2, 3 runs each. F2 ships if overlapping messages improve on
the decision model, correct abstention does not drop, and the language model is unchanged. 80 messages
can show large errors, not differences of a few points, and the report says so.

## Tests that must be seen failing first

- Tenant isolation on all three tables and every new route, with the owner succeeding as the control.
- A member without the permission gets 403 on every route; an admin succeeds.
- Two simultaneous run requests: exactly one 202.
- An agent that is non-routable, unpublished or in another tenant is never picked by a test.
- `no_answer` is not a pass when the expectation is the default assistant.
- A stored `onTie: "both"` loads, and exactly one agent is recorded as answering.
- F2: 0.45 / 0.40 / 0.15 is rescued; seven at 0.14, combined abstention of 0.60, an incomplete
  distribution, and any chat with a current agent are not.
- A knowledge base the caller may not read is never named on a card.
- A message the topic policy or the safety model blocks is `blocked`, not `passed`.
- A switch on the newest routed reply records one row; incognito, fixed chats and
  `correctsLatest: false` record none, and the pin succeeds every time.
- For both job kinds: an expired lease, a changed `attempts` or a cancel during the finish writes
  nothing.

## Review log

Astra 6.3, 2026-12-12: 4 blockers, 4 should-fixes, 1 nit. Accepted: F2 replaced with the narrow
rescue, atomic finish (F6), caller-scoped pool and KB names, shared evaluation half including the
safety model, pass-rate denominator and comparability, masking and no message copies in runs, explicit
sign-off of the two-writer change. Partly accepted: F3 stays, because corrections cannot be recovered
later, but the server finds the message itself instead of trusting a client id.
