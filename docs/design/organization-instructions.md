# Organization instructions

Status: reviewed (Astra, Gemini Neon), revised · Owner decision 2026-12-10: build it.

One block of instructions an organization's admins write once, applied to every answer every agent
gives in that organization: Just Chat, Knowledge Chat and every agent people build.

## 1. Why, and what it is not

- **Why.** Today a company that wants "always answer in formal Bahasa Indonesia" or "we are PT X, a
  bank; never present investment advice as ours" must paste that into every agent, and every new
  agent forgets it. Project instructions cover one project, agent prompts one agent. Nothing covers
  the whole organization.
- **Precedent.** Claude Team and Enterprise ship this as "Organization instructions": owner-set,
  applied to every conversation, capped at 3,000 characters, taking precedence over a member's own
  preferences on a best-effort basis. Gemini Enterprise lets admins add system instructions to an
  app's default assistant. OpenAI documents instructions scoped to a GPT. The pattern is
  established; the shape we copy is Claude's.
- **Not a security control.** Instructions are followed, not enforced, and a model can be talked
  into repeating them. Blocking topics, personal data and unsafe content stays in the guardrails
  (`decision-engine.md`). The admin UI says so, and says not to put secrets here.
- **Not routing input.** The router's decision call never sees these instructions. They change how an
  agent answers, not which agent answers.

## 2. Storage

- A new field on the tenant AI policy document (`tenant_ai_policies`, `agents-core::ai_policy`):

  ```rust
  pub struct AiPolicy {
      // …existing fields
      #[serde(default)]
      pub instructions: OrgInstructions,
  }
  #[serde(rename_all = "camelCase", deny_unknown_fields, default)]
  pub struct OrgInstructions {
      pub text: String,   // "" = none
  }
  ```

  It reuses what the policy already has: one row per tenant, `expectedVersion` optimistic
  concurrency, `ai_policy_versions` history, the version-only audit event, the write permission and
  `FORCE ROW LEVEL SECURITY`. No new table or route.
- `#[serde(default)]`: every stored policy loads unchanged with empty text. No data migration.
- **Normalisation and validation** in `agents-core`:
  - `AiPolicy::normalize(&mut self)`, called by the PATCH handler before `validate`: CRLF and lone CR
    become LF, then the text is trimmed.
  - `validate` emits pointers relative to the policy (`/instructions/text`); the endpoint already
    prefixes `/policy`.
  - At most `MAX_ORG_INSTRUCTIONS_CHARS = 3000` Unicode scalar values; no control characters other
    than `\n` and `\t`.
- **PATCH never clears it by omission.** PATCH replaces the whole document, so a client built before
  this field would wipe saved text on its next save. In the request DTO `instructions` is optional:
  absent keeps the stored value, `{"text": ""}` clears it. Tested through PATCH then GET.
- **Who can read it.** Writing needs the AI-policy write permission. Reading the policy document is
  wider today: the narrower admin roles that may read it (for example `users.manage`, `mcp.write`,
  `sso.write`) will see the text too. That is acceptable for instructions and is one more reason the
  UI says "no secrets". A separate permission would justify separate storage; we do not need one now.
- **Upgrades.** An older server rejects a policy with an unknown field. A single-binary deployment
  upgrades readers and writers together; a rolling multi-replica upgrade must finish before anyone
  saves instructions. Noted in the release notes.

## 3. Prompt composition

`build_system_prompt` (`routes_workspace/chat_context.rs`) assembles every chat system prompt.
New order:

1. Platform rules (unchanged).
2. **Organization instructions** — new, directly after the platform rules and before MCP skills and
   the per-user capability lines, so the block sits in a prefix that is the same for every member of
   a tenant.
3. MCP skills, per-user capability lines (unchanged, moved below 2).
4. Agent prompt, answer length, refused topics, only-from-sources (unchanged).
5. Project instructions, memory, attachments, sources (unchanged; data stays data).

The block:

```
<organization_instructions>
{text}
</organization_instructions>
The user's organization set these instructions for every agent. Follow them together with the
instructions below. When an agent's or a project's instructions conflict with them, follow the
organization's. Platform rules and restrictions (topics an agent must refuse, answering only from
sources) still apply.
```

- **Restrictions stack, preferences give way.** Platform rules win over everything. A restriction at
  any level (`refused_topics`, `only_from_sources`, a guardrail) still applies even if the
  organization text seems to allow more. Where two levels disagree on a preference (language, tone,
  format), the organization wins over agent, project and member.
- **No placeholders in v1.** The text is inserted literally. `{{user_name}}` comes from a member's
  editable nickname and `interpolate_prompt` does chained, unescaped replacements, so substituting it
  inside the organization block would let a member write into it; it would also make the prefix
  differ per member. `{{org_name}}` is not available at prompt-build time (the principal carries only
  the tenant id). `{{…}}` sequences are left exactly as typed. If placeholders are wanted later,
  they need single-pass interpolation with sanitised values and a tenant-scoped name read.
- **Delimiters state intent; they do not enforce it.** Agent, project, memory and knowledge-base
  text share the same system message. Memory, files and knowledge-base excerpts are already wrapped
  and labelled as data; that is unchanged.
- **The KB tool loop's closing instruction stays last.** `kb_tools.rs` appends a final platform
  instruction (plain Markdown) after tool use. It is a platform rule, so it wins on format.

## 4. Where it applies

| Call | Gets org instructions | Why |
|---|---|---|
| Chat answers (`chat_stream` / `chat_replies`, any agent, incl. the KB tool loop) | yes | the whole point |
| Incognito chats | yes | incognito turns off memory and saved history, not the organization's rules; the session keeps its own turns |
| Agent test (`agent_test.rs`) | yes | a test must answer the way production will |
| Agent evals (`agent_evals.rs`) | yes | scores must reflect production prompts |
| Router / decision call | no | §1: not routing input |
| Agent draft builder (`agent_draft.rs`) | no | it writes an agent's prompt; copying org rules into every agent would duplicate and freeze them |
| Memory extraction, safety guard, titles, summaries | no | system calls, not answers to a person |
| Local echo path (`chats/chat_stream.rs`, no model call) | n/a | nothing is sent to a model |

All three answer paths (chat, agent test, eval) call `build_system_prompt`; the one insertion covers
them once each passes the tenant's text in `PromptInputs`.

## 5. Loading

- **One policy snapshot per chat turn.** A chat turn loads the AI policy twice today: once to route
  (`decision.rs`) and once in `ChatContext::load` (`chat_context.rs`). Load it once in the turn and
  pass the same snapshot to both, so the answer uses the version the decision row records and a
  concurrent admin edit cannot split one turn across two versions.
- Agent test and evals load the policy once per request through the existing store.
- No policy row: `AiPolicy::default()`, so empty instructions.
- No cross-tenant cache holds the text. `AiPolicyCache` only caches compiled PII regexes keyed by
  `(tenant, version)`; keep it that way.

## 6. Admin UI (Admin → AI policy)

One card, "Organization instructions", directly under Agent routing:

- Description: "Every agent follows these in every chat. Don't include secrets: people can ask an
  agent to repeat them. To block content, use the guardrails below."
- Textarea with a live count (`1,240 / 3,000`), over-limit shown before saving.
- **Explicit Save and Discard**, unlike the instant-save controls elsewhere on the page: a long text
  must not create a policy version per keystroke. On a version conflict the draft is kept, the
  newer policy is loaded, and the person is told someone else saved; their text is never thrown away.
- Placeholder shows the shape only: "Answer in formal Bahasa Indonesia. We are PT Contoh, a
  logistics company…"
- Members do not see the text (as in Claude); they see the effect.

## 7. Tests

`agents-core`:
- Default is empty; a stored policy without `instructions` loads; 3,000 accepted, 3,001 rejected at
  `/instructions/text`; control characters rejected; CRLF normalised; whitespace-only stored empty.

`build_system_prompt` (unit):
- Block present directly after the platform rules and before MCP skills, capability lines and the
  agent prompt; absent when empty; `{{user_name}}` inside the text left literal; precedence sentence
  present; `refused_topics` / `only_from_sources` lines still present when org text is set.

Integration (`tests/it`, stub LLM that records every request):
- **Tenancy.** Tenants A and B save different marker texts so both sit at the **same policy
  version**; interleave their chat turns; each upstream request contains only its own marker.
- **Paths.** The marker reaches: a normal turn, an incognito turn, the KB tool loop, agent test and
  an eval run.
- **Router never sees it.** Assert the decision stub received at least one request (positive
  control), then that none of its requests contain the marker.
- **Admin API.** PATCH by an admin saves and normalises (CRLF, trim); a member gets 403; a PATCH that
  omits `instructions` keeps the stored text; `{"text": ""}` clears it; 3,001 characters returns 400
  with pointer `/policy/instructions/text`.

Mutation proofs (each must turn a test red, then be restored):
- (a) Drop the insertion in `build_system_prompt` → path tests red.
- (b) Cache the composed org block process-wide keyed only by policy version → tenancy test red
  (this is why both tenants share a version; a SQL-predicate mutation would stay green under RLS).
- (c) Send the block in the decision call → router test red.
- (d) Make omission clear the text → PATCH-omission test red.

## 8. Out of scope

- Placeholders in the organization text (see §3).
- Per-agent opt-out. If an agent may ignore them, they are not organization instructions.
- Several instruction sets by group or org unit; possible later as `appliesTo` rules on this field.
- A separate permission for editing instructions.
- Member-visible text, or member-level custom instructions (separate design).
