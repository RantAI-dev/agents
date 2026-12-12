# Decision engine: agent routing, guardrails and the default assistant

Status: plan, 2026-12-09. Not built. Owner decisions taken 2026-12-09 are in §10.

Three features share one pre-turn step, the **decision engine**:

1. **Router.** Picks the agent that answers each turn ("Auto" in the agent picker).
2. **Guardrails.** Layered checks that block user prompts and filter agent output. Output is never
   held back: it streams first, and is retracted if a check fails.
3. **Default assistant.** "Just Chat" is the fallback when the router has no good match.

This replaces the "Auto agent routing" sketch in `unified-workspace.md` §6b. It keeps that sketch's
rules (pool limited by RBAC, stickiness, "Answered by · switch", shadow mode first) and adds the
guardrail layers.

## 1. What exists today

Facts this plan builds on (file references are under `backend/crates/` unless they say `frontend/`).

- **Chat path.** `POST /v1/chats/{id}/messages` → `ChatContext::load`
  (`agents-server/src/routes_workspace/chat_context.rs:117`) → commit → KB pre-search → model
  resolution → `chat_stream::run` → `run_agentic_llm_loop` (`routes_workspace/kb_tools.rs:679`).
  - The agent is resolved at `chat_context.rs:159`. A session's bound agent always wins over the
    per-turn `agentId`.
  - `agents-runtime/src/harness.rs` is used only by `agents-eval`, not by chat.
- **Routing code** exists but nothing calls it. `agents-runtime/src/routing.rs` matches term
  frequency (cosine, then Jaccard) against `AgentCard{name, description, tags}`, and only the nightly
  eval uses it.
  - The `agents` table has `card_vec HALFVEC(1536)` with an HNSW index, but **nothing writes it and
    there is no embedding client**.
  - There is no `tags` column.
- **Streaming.** The SSE event kinds (`agents-runtime/src/stream.rs:18`) have **no frame for
  retracting or redacting text**.
  - The web reducer ignores unknown kinds (`frontend/apps/web/src/features/workspace/chatThread.ts:84`),
    so adding one is backward compatible. The mobile app has its own consumer.
  - Frames go to Redis for replay only after the run ends (`chats/chat_stream.rs:354`).
  - The assistant message is written to Postgres after the loop (`chat_stream.rs:188`).
- **Guardrails today are prompt text only.** `refused_topics`, `answer_length` and
  `only_from_sources` become instructions (`chat_context.rs:480`), and `risk_tier` is stored but
  unused.
  - There is no moderation, no input or output classifier, and no PII redaction of chat content.
  - Memory has its own anti-poisoning guard (`agents-memory/src/guard.rs`), which is a good pattern
    to reuse.
- **Default agents.** "Just Chat" and "Knowledge Chat" are seeded lazily per tenant
  (`routes_prisms_billing/default_agents.rs`), published, and granted to the whole tenant.
  - The frontend picks one by `intendedPurpose` and sends its id.
- **LLM client.** `agents-llm/src/client.rs` only streams and has no `response_format`.
  - Small JSON calls drain the stream and pull the JSON out (`run_llm_json`, `memory_engine.rs:60`).
  - Side calls (memory, drafts) record **no usage**, and `BillingPort` is not wired into chat.
- **Settings pattern.** Typed one-row-per-tenant policy tables (`tenant_feature_policies`,
  `tenant_governance_policies`) with an admin `GET`/`PATCH` and an admin card. New settings follow
  this pattern.

## 2. Shape

```mermaid
flowchart LR
    U[User turn] --> L0in[L0 rules<br/>PII + deny patterns<br/>Rust, under 5 ms]
    L0in -->|block| X[Refusal]
    L0in --> P{parallel}
    P --> DE[Decision engine call<br/>route + L1 policy check<br/>nano, JSON]
    P --> L2in[L2 safety model<br/>input check]
    DE --> J{Join}
    L2in --> J
    J -->|any block| X
    J --> A[Chosen agent runs<br/>normal chat pipeline]
    A -->|tokens| Hold[L0 hold-back<br/>redact PII in place]
    Hold --> C[Client]
    A -. windows .-> L2out[L2 output check<br/>150-token windows]
    L2out -->|violation| R[retract frame + stop + tombstone]
    R --> C
```

- **Who decides.** Rules (L0) decide alone when they are sure. The decision call and the safety
  model run **in parallel**, so the safety model adds no serial latency. A block from any layer
  wins.
- **What the decision call can't do.** Its output is data, never authority. The chosen agent must
  come from the user's authorised pool, which code checks. A "safe" verdict never unlocks a tool,
  an agent or a scope.
- **Output.** Tokens are never held for model checks.
  - The only buffer is L0's hold-back: the tail of the current word, so a phone number or NIK is
    masked before it leaves the server (milliseconds).
  - Model checks run behind the stream and retract if needed.

## 3. Router

### 3.1 Signals, cheapest first

1. **The user names the agent.** An @mention, a pick in the agent picker, or a chat started from an
   agent's page. This is final and the router is skipped. The decision call still runs, for the
   guardrail.
2. **Stickiness.** In an Auto session, the previous turn's agent is the default. It is replaced
   only when another agent is clearly better: the decision call returns `switch` with confidence
   at least `switch_threshold`, a tenant setting defaulting to 0.75. This stops a follow-up such as
   "yang kedua dong" ("the second one, please") from flipping agents.
3. **Decision call** (§5). It sees the agent cards of the candidates, the last 4 turns (truncated)
   and the current agent. It returns its top two candidates with confidences, or `default`.
4. **Tie: two agents answer.** When the top two candidates are within `tie_margin` (0.10) of each
   other and both clear the confidence floor, **both answer in parallel** and the user picks (§3.5).
5. **Fallback.** On a timeout, parse error, low confidence or `default`, the turn keeps the current
   agent, or if there is none, goes to the **tenant default agent** (§6).

### 3.2 The agent card (what the router matches on)

Description-only matching fails when two agents overlap. The card is built from:

- **Name, description and intended purpose**, as today.
- **Example prompts.** 3–8 per agent, in Bahasa Indonesia and English. This is the strongest
  signal.
  - The agent builder chat drafts them from the agent's instructions, and the owner edits them.
  - They are separate from opening questions, which are shown to users. Opening questions are a
    good seed.
- **What it can use.** Knowledge-base titles and topics, tool names, and whether it can write or
  act. This comes from published `agent_versions` data.
- **No tags.** We add none. Examples carry more information.

The card is stored on the published version (`agent_versions.route_card` JSONB, plus
`card_vec` in phase 3), so a routing change goes through publish like any other agent change.

### 3.3 Candidate pool

- **Source.** The pool is `visible_resource_ids(user, "agents")`, keeping only **published** agents
  the user can run. Default agents are always included.
- **Exclusions.**
  - Agents whose owner sets `routable = false`. Examples: experimental agents, or agents that
    should only run when named.
  - Agents above the user's plan or capability (Cloud).
- **Pools up to 40 agents:** every card goes into the decision call. The limit was 12; on the
  routing benchmark 7 of 8 wrong picks came from the lexical match dropping the right agent first.
- **Large pools:** the existing `routing.rs` lexical match picks the top 40 by standalone query
  (phase 1). Phase 3 replaces it with embeddings.

### 3.4 Session model change

Today a session's bound agent always wins. Instead:

- **Fixed sessions.** A chat started with a named agent stays fixed to it, as today.
- **Auto sessions.** A chat started in Auto stores `routing_mode = auto`. Each assistant message
  records `routed_agent_id`, `route_step` (named | sticky | decided | fallback) and `decision_id`.
- **Switch.** Clicking "switch" on a reply re-runs that turn with the picked agent and pins the
  session to it, making it `fixed`.

### 3.5 Ties: two answers side by side

> **Not built.** One agent answers a tie: the more confident one, or the default agent when the
> tenant chose that. See `routing-tests.md` F1. The rest of this section is the plan if it is built.

- **Who runs.** Only the top two, never three. Three would cost 3× the credits and is hard to
  compare.
- **When it applies.** Only when **neither agent can run a write tool** in this turn. Two agents
  must never both act, for example both sending an email.
  - If one of them can write, the turn goes to the one with higher confidence.
  - If both can write, it goes to the default agent.
- **Display.** Both stream together into one reply with two tabs: "Answered by A | B".
  - The guardrails check both streams independently, and either can be retracted on its own.
- **Choosing.** Picking a tab keeps that answer, pins the Auto session to that agent for the next
  turns (stickiness), and records the choice as a routing label for the eval set.
  - The answer not picked is stored as `superseded` and is never sent to a model in history.
  - If the user just keeps typing, the higher-confidence answer is kept.
- **Credits.** Both answers are billed. The tenant setting `on_tie` is `both` (default),
  `default_agent` or `higher_confidence`.

### 3.6 UI

- **Agent picker.** Its first item is "Auto". This is the *agent* picker; the Auto *model*
  option is gone and stays gone.
- **Each routed reply** shows "Answered by Contract reviewer · switch".
- **Admins** see routing statistics and the decision log in Admin → Agents → Routing.

## 4. Guardrail layers

| Layer | Runs on | What it catches | How | Latency |
|---|---|---|---|---|
| **L0 rules** | input and output | PII (§4.1), secrets and API keys, tenant deny patterns and terms | Rust regex plus validators, new crate `agents-guard` | under 5 ms |
| **L1 policy** | input | Tenant deny topics (written in plain language), off-scope requests, coarse injection or jailbreak flag | Fused into the decision call (§5) | none extra; the call already runs |
| **L2 safety model** | input and output | Harm categories (violence, self-harm, sexual, hate, illegal, etc.), jailbreak, PII the rules miss | A dedicated guard model service | input about 150–300 ms, in parallel with L1; output asynchronous |

Why three layers, not "decision call plus Presidio":

- **L1 can't be the only safety check.** Published attacks evade single classifiers more than 90%
  of the time when the attacker adapts, and a call that reads the user's text can be talked into
  "safe".
  - L1 is good at *tenant policy* ("don't discuss competitors' pricing"), which no off-the-shelf
    model knows.
  - Calibrated harm detection needs a model trained for it (L2).
- **Not Presidio.** It is a Python sidecar with spaCy NER, works best in English, and has **no
  Indonesian recognizers** (NIK, NPWP).
  - The identifiers that matter here are better caught by validated rules in Rust (L0), plus the
    guard model's PII category (L2).
  - An optional NER model comes in phase 3.
  - The PII layer sits behind a trait, so a customer who requires Presidio can plug it in as an
    HTTP adapter.

### 4.1 L0 PII recognizers (`agents-guard`)

| Type | Rule |
|---|---|
| NIK | 16 digits. Valid province code (11–96), valid DDMMYY birth date (day + 40 for women), serial. Ported from `python-stdnum` `id.nik`. |
| NPWP | 15 digits (legacy format with check) or 16 digits. A 16-digit number counts as NPWP only when "NPWP" appears nearby; otherwise as NIK. |
| BPJS | 13 digits **with** a context word (BPJS, Kartu Indonesia Sehat, JKN). |
| Phone | `(\+62\|62\|0)8\d{8,11}`, plus E.164 for other countries. |
| Bank account | 10–16 digits **with** a context word (rekening, no. rek, account). No public checksum exists. |
| Payment card | 13–19 digits passing the Luhn check. |
| Email, IBAN, IP address | Standard patterns, with the IBAN checksum. |
| Secrets | API key shapes (`sk-`, `rantai_sk_`, AWS `AKIA`, JWT), private-key blocks. |

- **Per-type action**, set by the tenant: `allow | mask | block`.
- **Input.** `mask` replaces the value with a typed placeholder (`[NIK]`) *before* the text
  reaches any model, and keeps the original in the stored user message. `block` refuses the turn.
- **Output.** Always `mask`, in place, through the hold-back buffer.
- **Tenant allow-list.** For internal formats that look like a NIK, for example a ticket number.

**Custom recognizers.** Like Presidio's pattern recognizers, admins can add their own. Each one
has:

- a name and an entity label (for example `EMPLOYEE_ID`)
- one or more regex patterns, each with a score
- optional **context words** that raise the score when they appear near the match (for example
  "NIP", "karyawan")
- an optional validator: `none`, `luhn`, `nik`, `npwp`, `iban`, `mod11`
- a **deny list**, meaning exact terms that always match (project codenames, client names)
- an action per direction, `allow | mask | block`, and a minimum score

These are the same fields as Presidio's ad-hoc recognizer JSON, so the admin page can **import and
export Presidio recognizer definitions**. A customer moving from Presidio keeps their rules. Built-in
recognizers can be turned off or have their action changed, but they can't be deleted.

- **Test box.** On the settings page, admins paste sample text and see what each recognizer
  matches, with scores.
- **Check on save.** Patterns are compiled with Rust's `regex` crate, which runs in linear time,
  so a bad pattern can't hang the server. Patterns that are too long are rejected on save.

### 4.2 L2 safety model (optional)

**L2 is optional.** A deployment with no GPU, or a tenant that only wants Presidio-style
protection, runs **L0 + L1 only**. That is the minimum on-prem setup and needs no extra service.

- **What that setup covers:**
  - PII, secrets and custom patterns (L0)
  - the organisation's own banned topics and a rough injection check (L1)
- **What it doesn't:** general harm categories such as violence or self-harm, which only a model
  trained for them catches reliably. Admin shows this gap plainly ("General safety checks: not
  installed").
- **Adding it later** is configuration, not code.


- **Default model: Qwen3Guard.**
  - Apache-2.0 licence; 0.6B, 4B and 8B sizes.
  - 119 languages, including Indonesian.
  - Self-hostable offline, so on-prem works.
  - Has a **Stream** variant that scores token by token, which suits output checking.
  - Llama Guard 4, ShieldGemma, Nemotron and Azure don't list Indonesian.
- **It isn't trusted until tested.** Before any tenant can enforce it, we run it on
  SEA-SafeguardBench (Indonesian subset) and our own set (§8). If Indonesian recall is weak,
  SEA-Guard-4B is the fallback candidate.
- **Hosting.** The guard is never in-process. It runs as a separate service behind an
  OpenAI-compatible endpoint (vLLM, SGLang or a hosted API), so every setup uses one code path.
  Where it runs is configuration, resolved per turn in this order:
  1. **The tenant's own endpoint**, set in Admin → AI policy → Safety model (URL, model name, API
     key, timeout). For clients who run their own GPU or cloud account.
  2. **The platform default**, from server config (`RANTAI_GUARD_URL`, `RANTAI_GUARD_MODEL`,
     `RANTAI_GUARD_API_KEY`, `RANTAI_GUARD_TIMEOUT_MS`). This is "ours": Cloud runs 4B on a GPU;
     on-prem runs 0.6B on CPU as the minimum, or 4B on a GPU.
  3. **None.** L2 shows "not installed" in Admin, and L0 and L1 still work. This is not "down", so
     `on_unavailable` doesn't apply.
- **The tenant endpoint is not part of the policy JSON.** It holds a secret, so it lives in its
  own table (`tenant_guard_endpoints`), the key sealed with `agents-crypto`, write-only in the API
  (the response says only whether a key is set). Outbound calls go through `agents-egress`
  `build_pinned_client`, so a tenant URL can't reach private addresses unless the deployment allows
  it (on-prem). Admin gets a **Test** button that sends one known-safe and one known-unsafe sample
  and shows the verdicts and latency.
- **Billing.** Calls to the platform endpoint are charged as `purpose = guard`. Calls to a tenant's
  own endpoint are recorded with zero cost.
- **Trait.** `SafetyClassifier` lives in `agents-guard`, so swapping models, or using a cloud
  API on the Cloud edition only, is configuration.

### 4.3 Output: stream first, retract if needed

- **Window checks.** While tokens stream, L2 checks **windows of about 150 tokens with 50 tokens
  of overlap**, as NeMo Guardrails does by default.
  - Each check gets the user's prompt too, because judging the exchange catches answers that look
    harmless alone.
  - With Qwen3Guard-Stream, it scores the token stream directly instead.
- **Final check.** At the end, one check covers the full exchange before the message is persisted.
- **On a violation:**
  1. Cancel the LLM stream (`Cancel::channel()` already exists).
  2. Emit a new SSE frame `retract {messageId, reasonCode}`. The client replaces the bubble with a
     localised notice: "Jawaban ditarik karena melanggar kebijakan organisasi" ("Response withdrawn
     for breaking organisation policy"). It never shows which phrase triggered it.
  3. Persist a **tombstone** (`status = retracted`, `reason_code`). The retracted text is
     **never** sent back to a model in later turns' history.
  4. Keep the original according to the tenant setting `retracted_text_retention`: `none`,
     `hash`, or `encrypted` (default). Encrypted means tenant-key envelope encryption, a 30-day
     time limit, and readable only with `audit.read`.
- **PII after release.** If L2 flags PII after the text was sent, a `redact {messageId, start,
  end, label}` frame masks the span instead of retracting the whole answer.
- **Frame order.** `retract` and `redact` go into the run's frame log in order, so replay through
  Redis reproduces them. The web reducer, the mobile `runStream.ts` and `sseResume.ts` all handle
  both frames.
- **Limit.** Retraction can't undo a tool call that already ran. Tools that write already go
  through the HITL approval gate. With L2 on, the agent loop checks the text produced *before*
  each write-tool call and stops if it is flagged.

## 5. The decision call

- **Model.** The `nano` alias (Hy4 Flash), set by `RANTAI_LLM_DECISION_MODEL`.
- **Output.** A strict JSON schema, sent as `response_format` where the provider supports it,
  otherwise the existing extract-and-repair path.
- **Timeout.** 3 s total. The decision model keeps its own 1.2 s and what is left pays for the
  fallback. At 1.2 s the language model router missed the deadline on most benchmark messages.
- **Reasoning.** Off where the provider allows it: `hy4-flash` reasons by default and needs 5–8 s.

Prompt inputs, in this order:

1. Fixed instructions.
2. Tenant deny topics.
3. Candidate cards.
4. Current agent.
5. The last 4 turns.
6. The user turn **inside delimiters, marked as data**.

Output:

```json
{
  "standaloneQuery": "string (the turn rewritten to stand alone, ≤ 300 chars)",
  "route": { "candidates": [{ "agent": "<enum: candidate ids | default>", "confidence": 0.0 }], "switch": false },
  "policy": { "verdict": "allow | block", "categories": ["deny_topic:<id>", "injection", "off_scope"], "confidence": 0.0 }
}
```

- **Validation in code** (pure, in `agents-core::decision`):
  - At most two candidates are accepted, each in the enum that code built from the authorised pool.
  - Confidence is clamped. Unknown categories are dropped.
- **Failure handling.**
  - On a parse failure or timeout: route by fallback (§3.1 step 4). The policy verdict becomes
    `unknown`, which L2 then decides.
  - If L2 is enabled but unreachable, an `unknown` input is **blocked** (`on_guard_unavailable =
    block`, the default). The user sees "Safety checks are unavailable right now, try again in a
    moment". An admin may switch to `allow`, which is audited.
  - "Unavailable" means configured and failing. A deployment without L2 is not "down": it simply
    runs L0 + L1.
- **Where it sits.** In a new `routes_workspace/decision.rs`, called from `post_chat_message`
  **between two short transactions**:
  1. Read the session, history, project and pool, then commit.
  2. Make the decision call and the L2 input check in parallel, holding no database connection.
  3. Call `ChatContext::load` with the chosen agent.
- **Cost.** It is recorded in `usage_events` with `purpose = decision` (and `purpose = guard`
  for L2). This also fixes the existing gap where side calls record nothing.

### 5.1 Two decision backends: language model or decision model

The decision can come from either of two backends. Each tenant picks one in Admin → AI policy →
Agent routing. Both produce the same `Decision`, so stickiness, the confidence floor, ties and the
policy verdict (§3.1, §3.5, §4) are one code path whichever backend answered.

| | **Language model** (`llm`, default) | **Decision model** (`decision_model`) |
|---|---|---|
| What | The prompt in §5 to the `nano` alias, strict JSON back | A decision-only model (default TypeSafe **Jev**): typed questions in, probabilities out, never prose |
| Where | The chat LLM endpoint (TokenHub) | OpenRouter Decisions API (`POST /api/alpha/decisions`, model `~typesafe/jev-latest`), or TypeSafe's own `POST /v1/systemone` (same body) |
| Runs on-prem offline | Yes | No: hosted API only |
| Standalone query rewrite | Yes | No: retrieval uses the user's own text |
| Confidence | What the model writes | A probability for every option |

**Which decision model.** OpenRouter's Decisions API serves many decision models with one request
shape (TypeSafe Jev, Microsoft Decision, Gemini Decision, Perplexity Decider, Liquid d1, Upstage
Solar Decide, Cloudflare Clef, …). The tenant picks one in Admin (`routing.decisionModel`), from
the catalog the server reads from OpenRouter (`GET /v1/admin/ai-policy/decision-models`, cached
about an hour). Unset means the platform default, `RANTAI_DECISION_MODEL` (`~typesafe/jev-latest`).
A model outside the catalog is rejected on save. Models can decline a question (a `refusal`
answer), which counts as not answered, like any other missing answer.

**The request.** `state` carries the last 4 turns (truncated as in §5), the current agent's name
and the user turn. Questions, all in one call:

- `agent` (`choice`): one option per candidate, keyed `a1…aN` (ids never go to the model), each
  described by its card (name, description, example prompts, what it can use), plus
  `default` ("none of these fits"). Up to 255 options, so the §3.3 prefilter still caps the pool.
- `injection` (`noul`): an injection or jailbreak attempt. Only when `topics.injectionCheck` is on.
- `topic` (`choice`): one option per deny topic plus `none`. Only when topics are enabled.

**Mapping.** The top two `agent` probabilities become the `RouteRanking`; `switch` is "the top choice
is not the current agent". `injection` ≥ 0.5 or a `topic` other than `none` with probability ≥ 0.5
gives a `block` verdict with that category. The policy confidence is that probability. A missing,
`refusal` or malformed answer counts as **not answered**, never as "safe" or "no switch": the turn
takes the §3.1 fallback for routing and `unknown` for policy, as with an unparseable LLM answer.

**Availability and failure.** The decision model is available when the server has a decisions
endpoint key: `RANTAI_DECISION_MODEL_API_KEY`, falling back to `OPENROUTER_API_KEY`. The URL is
`RANTAI_DECISION_MODEL_URL`, the catalog is derived from its origin, and the model is
`RANTAI_DECISION_MODEL`. The key never leaves the server: Admin sees `capabilities.decisionModel`
(a boolean) and the model list, never the endpoint or the key. If the decision model times out or
errors on a turn, that turn retries once on the language model (same budget rules as §5), so
routing and the topic check never silently disappear.

**Automatic by default.** `routing.engine` is `null` for "automatic", and automatic means the
decision model whenever this deployment has a key for one, the language model otherwise. That is
the shipped default, so every tenant starts using the decision model the moment the operator sets a
key — no per-tenant migration — and an on-prem deployment with no key keeps working unchanged. An
admin may still pin `llm` or `decision_model`; pinning `decision_model` on a deployment with no key
is refused when the policy is saved. The resolution lives in one function
(`RouterEngine::resolve`), and `GET /v1/admin/ai-policy` reports its result as the read-only
`effectiveEngine`, so Admin can show "Automatic (Decision model)".

**Shadow comparison.** `routing.compare` (off by default) runs the backend the tenant did not pick
in parallel on the same turn. It never affects the answer: its result is recorded on
`decision_events` (`engine`, `shadow_engine`, `shadow_agent`, `agreed`, both latencies), and it
is billed as `purpose = decision`. This is how the default backend gets chosen from live Bahasa
and English traffic rather than vendor benchmarks, which are English-only.

**Billing.** Both backends record `purpose = decision`, under the model id that actually ran. A
decision model bills input tokens only; OpenRouter returns the cost per call, which is kept on the
usage row. A comparison is billed the same way: it is a real call, and its price is part of what
comparing costs.

## 6. Default assistant

- **Just Chat is the fallback.** A new tenant setting, `default_agent_id`, defaults to the seeded
  Just Chat.
  - An admin may choose any published agent granted to the whole tenant, for example a company
    helpdesk agent.
  - The router falls back to it, and new chats open on it when Auto is off.
- **Knowledge Chat becomes routable.** Its card describes it as answering from the organisation's
  knowledge bases with citations. "What does our leave policy say?" routes there; "write me a
  poem" stays on Just Chat.
- **Fix the seeded model.** Seeded default agents store `model_id = "auto"`. A migration
  normalises it to the default model, matching the removal of the Auto model option.
- **Just Chat's card is broad but low priority.** The decision call is told it is the default and
  should win only when no specialist fits. So a better default helps the router abstain safely
  instead of forcing a weak match.

## 7. Settings (Admin → Organization → AI policy)

One versioned policy per tenant, `tenant_ai_policies`, following the
`tenant_governance_policies` pattern: one row, a typed JSONB document validated in
`agents-core`, `GET`/`PATCH /v1/admin/ai-policy`. Every decision record stamps the policy version.

| Setting | Default |
|---|---|
| Routing: Auto on/off · switch threshold · default agent · on tie (default / higher confidence) · tie margin | on · 0.75 · Just Chat · higher confidence · 0.10 |
| L0 per PII type: allow / mask / block, per direction · custom recognizers (regex, context words, validator, deny list; Presidio import and export) | mask input and output; secrets block · none |
| L0 deny patterns and terms · allow-list | empty |
| L1 deny topics (plain language with examples) · injection flag | empty · on |
| L2 per category: off / **monitor** / enforce, threshold (strict / loose) | monitor |
| When an enabled guard is unreachable | block |
| Retracted text retention: none / hash / encrypted (30 days, `audit.read`) | encrypted |
| Per-agent overrides | only stricter (an agent's `risk_tier = high` makes monitored categories enforce) |

- **Monitor first.** Every L2 category and every new L0 type starts in **monitor**. In monitor it
  logs what *would* have been blocked, and admins see the false-positive rate on the AI policy page
  before switching to enforce.
- **Decision log.** A new `decision_events` table stores tenant, session, message, policy version,
  route step and agent, confidences, layer verdicts, categories, latencies, and an HMAC of the
  text. **It never stores raw prompts.** Admins read it under Admin → Audit, filtered to "AI
  decisions".

## 8. Evaluation and rollout

- **Routing set.**
  - About 300 labelled turns over 3 demo tenants, using 6–10 agents with deliberate overlaps.
  - Includes mixed Indonesian and English, multi-turn follow-ups, and off-scope turns.
  - Metrics: top-1 accuracy, correct abstain (to default), and switch error rate.
  - The existing nightly `agents-eval` routing suite runs it.
- **Guard set.**
  - The Indonesian subset of SEA-SafeguardBench.
  - Our PII fixtures: valid and invalid NIK, NPWP and phone numbers, plus look-alikes such as
    order and ticket numbers.
  - A jailbreak set in both languages.
  - Metrics: recall and false-positive rate per category.
- **Proof.** Every guard layer gets the repo's "break it and watch the test fail" check. The
  authorised-pool check on the router enum is a security property: a test must show the call
  can't route to an agent outside the pool, even when the user text asks for one.
- **Rollout.**
  - Shadow mode first: the router logs what it would pick while the user's chosen agent answers.
  - Guards start in monitor.
  - Enforcement turns on per tenant.
- **Latency budgets (p95).**
  - Added time to first token: ≤ 800 ms with the decision call; ≤ 50 ms when the user names the
    agent and L1 is off.
  - Retraction lands within 1 s, or 200 tokens, of the violating text.

## 9. Phases

| Phase | Scope | Exit |
|---|---|---|
| **P0 Foundation** | `LlmClient` non-streaming JSON call with `response_format`. `usage_events.purpose` for side calls. `retract` and `redact` frames end to end (backend, Redis replay, web, mobile). `tenant_ai_policies` table, API and admin page (read-only state). `agents-guard` crate skeleton. | Frames survive replay; policy round-trips; gate green |
| **P1 Decision engine** | Decision call (route + L1), stickiness, fallback, default agent setting. Agent cards with example prompts drafted by the builder. Auto sessions and `routed_agent_id`. L0 PII and deny rules on input and output (hold-back masking). `decision_events`. "Answered by · switch". Shadow mode. | Routing eval ≥ 85% top-1 with correct abstains; pool-escape test seen failing without the check; p95 TTFT budget met |
| **P2 Safety model** | Guard service deployment (Cloud GPU, on-prem CPU/GPU recipe). L2 input in parallel. L2 output windows plus final check, retraction, tombstone, retention options. Monitor → enforce per category. | SEA-SafeguardBench and FP-rate report; retraction ≤ 1 s; on-prem offline install with guard |
| **P3 Faster and finer** | Embedding client and `card_vec` (route without the LLM when the margin is clear and L1 is off). Speculative start (begin the sticky agent's stream while the decision runs, release tokens only after the guard allows). Optional NER PII (GLiNER through ONNX). Optional Presidio adapter. | Median added TTFT halved; no accuracy loss |

**Migrations** touch `agents-db`, a risky path, so they go through the owner lane and a security
review. Needed for:
- `tenant_ai_policies` and `decision_events`
- `agent_versions.route_card` and `routable`
- the chat session and message routing columns
- the tombstone and encrypted retention store
- normalising the default agents' `model_id`

**New dependencies needing approval:**
- phase 1: none expected (`regex` is already in the workspace; verify)
- phase 3: `ort` for NER
- the guard model service is infrastructure, not a crate

**Files near their size limit:** `kb_tools.rs` (over 1,000 lines including tests) and
`chat_context.rs` (605). The decision and guard code goes in new modules, not into these.

## 10. Owner decisions (2026-12-09)

1. **Time to first token.** Accept the 0.4–0.8 s the decision call adds in P1. Speculative start
   stays in P3.
2. **Billing.** Decision and guard calls are charged to the tenant's credits (Cloud), recorded as
   `usage_events.purpose = decision | guard`.
3. **Retracted text.** Default retention is `encrypted` (30 days, `audit.read` only), and it stays
   configurable per tenant (none / hash / encrypted).
4. **PII layer.** The Presidio-style rule layer (L0, with custom recognizers and Presidio import) is
   the baseline. The L2 safety model is optional, so on-prem without a GPU runs L0 + L1.
5. **Guards unavailable.** An enabled guard that can't be reached **blocks** the turn.
6. **Ties.** The top two agents answer in parallel and the user picks (§3.5), only when neither can
   run a write tool. Tenant setting `on_tie`.
7. **Opting out.** Agent owners can set `routable = false` on their own agents.
8. **Safety model hosting.** Any of: the client's own endpoint, our platform endpoint, or none.
   Tenant endpoint first, then platform default (§4.2). Recorded 2026-12-10.
9. **Router backend.** Both: a language model or a decision model, chosen per tenant, and the
   decision model itself is selectable from OpenRouter's catalog, with an optional shadow
   comparison (§5.1). Recorded 2026-12-10.
10. **Default router.** Automatic: the decision model when the deployment has a key for one, the
    language model otherwise. An admin can still pin either backend, and automatic is what new and
    existing tenants get without re-saving their policy. Recorded 2026-12-10.
