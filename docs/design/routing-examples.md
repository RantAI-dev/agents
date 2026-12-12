# Routing examples: turn a correction into a fix

Status: accepted by the owner 2026-12-12, after a review by Astra 6.3. Builds on `routing-tests.md`.

## Why

Test routing shows which agent Auto picks wrongly, but leaves the admin to work out a fix. The fix that
works on both engines is an example prompt on the agent that should have answered. Measured on the
routing benchmark: "Bon taksi dari bandara diganti kantor nggak?" went to the wrong agent in every run;
one differently worded example on Expense Claims fixed it in 4 of 4 runs (both engines) and no other
message moved to a wrong agent on the decision model.

Rejected: an organization system prompt (the language model judges safety in the same call, and the
decision model has no prompt), keyword rules (they miss paraphrases and mixed language), automatic
learning from switches (a switch may be taste). Per-agent "not for" text waits for evidence that
examples are not enough.

## What the admin sees

1. Try a message, pick the agent that should answer, **Save as test**. When that differs from Auto's
   pick, or on any failed test: **Improve routing**.
2. The message becomes an editable example for that agent. **Check** runs the other saved tests with and
   without it.
3. The result lists what it fixes and what it breaks. **Add example** makes it live. It can be removed
   at any time in the same card.

## Data

Migration `0040_routing_examples.sql`, additive, forced RLS, same grants style as 0039.

- `routing_examples`: `id, tenant_id, agent_id, text, created_by, created_at`. FK `(tenant_id, agent_id)`
  to agents, `ON DELETE CASCADE`. Unique on `(tenant_id, agent_id, lower(btrim(text)))`.
  SELECT, INSERT, DELETE only: an edit is a delete and an add.
- `routing_test_runs` gains `proposal_agent_id UUID NULL`, `proposal_text TEXT NULL`,
  `source_case_id UUID NULL`, `preview JSONB NULL`. `proposal_agent_id IS NOT NULL` marks a **preview**.
  A preview is never a test run: it is left out of the run list, `GET /routing/runs/{id}`, the latest
  case results, and the newest-20 retention. Previews have their own retention: the newest 5.
  Previews and runs share the one-active index, so they cannot overlap.

Examples are kept apart from the agent on purpose. The admin and the agent's owner can be different
people; adding one must not edit, publish or version someone else's agent.

## Effect on routing

`pool_cards` appends the workspace's examples to the owner's published ones, in creation order, skipping
case-insensitive repeats. Chat, Try, runs and previews all read cards there, so nothing else changes.
Only agents granted to the caller are read: the default agent is in every pool, but its examples do not
follow it to people it is not shared with. Cards stay untrusted data: folded to one line, with quotes and
message delimiters escaped.

## API (all need the AI-policy permission unless stated)

| Route | Behaviour |
|---|---|
| `GET /v1/admin/routing/examples` | `{data: [RoutingExample]}`, oldest first. `RoutingExample = {id, agentId, agentName, text, createdBy, createdAt}`; `agentName` null when the reader cannot open the agent |
| `POST /v1/admin/routing/examples` | `{agentId, text}` → 201 `RoutingExample` |
| `DELETE /v1/admin/routing/examples/{id}` | 204; 404 for another tenant's |
| `POST /v1/admin/routing/previews` | `{agentId, text, engine?, sourceCaseId?}` → 202 `RoutingPreview`; 409 `routing_run_active` |
| `GET /v1/admin/routing/previews/{id}` | `RoutingPreview` |
| `POST /v1/admin/routing/previews/{id}/cancel` | as for runs |
| `GET /v1/admin/ai-policy/default-agents` | `{data: [{id, name}]}`: agents the policy save would accept as default (`is_tenant_published_agent`) |
| `GET /v1/agents/{id}/routing-examples` | `{data: [{id, text, createdAt}]}`, for whoever may open the agent's editor (Agents page on, edit grant, agent not deleted), so owners can see what was added |

Validation, for an add and a preview alike, as field errors: `/text` 1–200 characters after trimming, no
NUL, masked with the tenant's L0 policy as saved tests are; `/text` `duplicate` when the agent already has
it (owner's published or workspace example); `/agentId` `invalid_value` when the agent is not in the
caller's unfiltered pool or is the default agent; `/agentId` `too_many` at 8 workspace examples. Adds take
an advisory lock per tenant so the cap and the duplicate check cannot race. Adds and removals write an
audit event with ids only, like other AI-policy changes.

`RoutingPreview = {id, status, agentId, agentName, text, engine, answeredEngine, answeredModel,
totalCases, completedCases, errorCode, summary, source, changes, createdAt, finishedAt}`

- `summary = {checked, fixed, broken, stillWrong, silent, unavailable}`, null until finished.
- `source = {before, after}` for `sourceCaseId`, or null.
- `changes = [{caseId, kind: "fixed" | "broken", before, after}]`, with `RoutingResult` for both.

## How a preview judges

Every saved test is evaluated twice through the same `evaluate_message`: once with today's pool, once
with the proposal added to the target's card. Same policy, engine, model and permissions.

- **The source test, and any test whose message equals the example, count in no total.** Passing the
  message it was made from proves little. The source is reported apart.
- **A change must repeat.** When one side passes and the other does not, both are asked once more; it is
  `fixed` or `broken` only if the second pair agrees. Routers vary between identical runs.
- **Silence is not a change.** `no_answer` on either side is `silent`, never `fixed` or `broken`. The
  language model misses its deadline on 3–19 of 72 messages per run. The same goes for a pair answered
  by two different routers after a failover.
- **A new block is damage.** `blocked` is an answer: a test that passed and is now refused is `broken`.
- **Only what still exists counts.** Tests deleted or edited during the check leave the totals, and a
  deleted or unpublished agent, or one that became the default, ends it with `unavailable`.
- An expected agent outside the pool is `unavailable`, with no model call.
- `checked` counts the tests where the same router answered both sides. Status is `passed` when nothing broke, `failed`
  when something did, `error` with a null code when nothing could be checked. With no saved tests
  besides the source, only the source is evaluated and the status is `passed` with `checked: 0`.

Four tests run at a time, the sides of one test in order. The run is checked before every
model call, so a cancelled one asks nothing more; calls in flight finish, because their cost is recorded.

The job reuses the routing job kind, lease, heartbeat, cancel and fenced finish. An add does not require a
preview, and the server does not pretend it does.

## Settings that mislead today

- **Ties on the decision model.** Both agents must reach 0.5 and probabilities sum to 1, so only an
  exact split ties. The tie setting and margin show only when the language model routes.
- **Test routing starts a new chat** every time, so it cannot test the switch threshold. It says so.
- **Default agent** offers agents the save rejects. It uses `default-agents` instead.

## Tests that must be seen failing first

- Tenant isolation on the table and every route, with the owner of the data succeeding as the control.
- A member without the permission gets 403 on each admin route; someone who cannot edit the agent cannot
  read its examples.
- An added example reaches the card the router reads, in chat and in Try; a removed one does not.
- An example for an agent the chatting person cannot use never appears in that person's prompt.
- A preview writes no example, does not change live cards, latest results or the run list.
- The source test is not in the totals; a change that does not repeat is not reported; silence is not
  `broken`.
- Two simultaneous adds at 7 of 8: exactly one succeeds. A preview during a run gets 409.
- Nothing about the agent changes: same version, same published version, same draft.
