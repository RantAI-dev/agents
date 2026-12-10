# Organization instructions

Status: draft for review · Owner decision 2026-12-10: build it.

One block of instructions an organization's admins write once, applied to every answer every agent
gives in that organization: Just Chat, Knowledge Chat and every agent people build.

## 1. Why, and what it is not

- **Why.** Today a company that wants "always answer in formal Bahasa Indonesia" or "we are PT X, a
  bank; never give investment advice as if it were ours" must paste that into every agent, and
  every new agent forgets it. Project instructions cover one project; agent prompts cover one agent.
  Nothing covers the whole organization.
- **Industry precedent.** Claude Team and Enterprise ship exactly this ("Organization
  instructions": owner-set, applied to every conversation, capped at 3,000 characters, taking
  precedence over a member's personal preferences). ChatGPT Business and Gemini Enterprise put
  shared instructions inside agents (GPTs, Gems) instead and have no enforced org-wide block, per a
  hands-on review and an open OpenAI community request. So the pattern is established, not exotic.
- **Not a security control.** Instructions are followed, not enforced; a determined prompt can talk
  a model out of them. Blocking topics, personal data and unsafe content stays in the guardrails
  (`decision-engine.md`). The admin UI says so in one line.
- **Not routing input.** The router's decision call never sees these instructions. They change how an
  agent answers, not which agent answers, and keeping them out keeps the decision call small.

## 2. Storage

- A new field on the tenant AI policy document (`tenant_ai_policies`, `agents-core::ai_policy`):

  ```rust
  pub struct AiPolicy {
      // …existing fields
      #[serde(default)]
      pub instructions: OrgInstructions,
  }
  pub struct OrgInstructions {
      pub text: String,   // "" = none
  }
  ```

  It inherits everything the policy already has: one versioned row per tenant, `expectedVersion`
  optimistic concurrency on `PATCH /v1/admin/ai-policy`, the AI-policy permission, the audit event
  on save, and RLS. No new table, route or permission.
- `#[serde(default)]` means every stored policy loads unchanged (empty text). No data migration.
- **Validation** (in `agents-core`, field errors under `/policy/instructions/text`):
  - at most `MAX_ORG_INSTRUCTIONS_CHARS = 3000` Unicode scalar values after trimming;
  - no NUL or other control characters except `\n` and `\t`;
  - stored trimmed; whitespace-only is stored as `""`.

## 3. Prompt composition

`build_system_prompt` (`routes_workspace/chat_context.rs`) is the one place a chat system prompt is
assembled. Order today: platform rules → per-user capability lines → agent prompt → project
instructions → user memory (as data) → design system / files / sources (as data).

New order (only one insertion):

1. Platform rules (unchanged).
2. Per-user capability lines (unchanged).
3. **Organization instructions** — new.
4. Agent prompt, answer length, refused topics, only-from-sources (unchanged).
5. Project instructions, memory, attachments, sources (unchanged).

The block is wrapped so its authority and precedence are explicit:

```
<organization_instructions>
{text, interpolated}
</organization_instructions>
These instructions come from the user's organization and apply to every agent. If an agent's or a
project's instructions conflict with them, follow the organization's.
```

- **Precedence:** platform > organization > agent > project > user. Memory, knowledge-base text,
  files and tool output stay *data* and are never promoted to instructions, whatever they say.
- **Interpolation:** the existing `interpolate_prompt` placeholders (`{{user_name}}`, `{{today}}`,
  `{{project}}`) plus a new `{{org_name}}`. An unknown `{{…}}` is left as typed.
- **Prompt caching:** the block is identical for every turn in a tenant, so it sits in the stable
  prefix; per-turn material stays at the tail.

## 4. Where it applies

| Call | Gets org instructions | Why |
|---|---|---|
| Chat answers (`chat_stream` / `chat_replies`, any agent, incl. the KB tool loop) | yes | the whole point |
| Incognito chats | yes | incognito turns off memory and history, not the organization's rules |
| Agent test (`agent_test.rs`) | yes | a test must answer the way production will |
| Agent evals (`agent_evals.rs`) | yes | same reason; scores must reflect production prompts |
| Router / decision call | no | §1: not routing input |
| Agent draft builder (`agent_draft.rs`) | no | it writes an agent's prompt; org rules are added at answer time, so copying them into every agent would duplicate and freeze them |
| Memory extraction, safety guard, titles, summaries | no | system calls, not answers to a person |

`agent_test.rs` and `agent_evals.rs` already call `build_system_prompt`, so the one insertion
covers them once they pass the tenant's text in `PromptInputs`.

## 5. Loading

- The chat path already loads the AI policy for the turn (routing and guards). Reuse that load; do
  not add a second query per turn.
- Agent test and evals load the policy once per request through the same `agents-db` helper.
- A tenant with no policy row uses `AiPolicy::default()`, so empty instructions.

## 6. Admin UI (Admin → AI policy)

One card, "Organization instructions", above the guard cards:

- Description: "Every agent follows these in every chat. Use guardrails below to block content."
- Textarea with a live character count (`1,240 / 3,000`), saving like the rest of the page, with
  the existing save indicator and conflict handling.
- A short placeholder showing the shape, not a template to keep: "Answer in formal Bahasa
  Indonesia. We are PT Contoh, a logistics company…"
- Placeholder help: `{{user_name}}`, `{{org_name}}`, `{{today}}`, `{{project}}`.

Members do not see the text. That matches Claude, and an organization may not want its
instructions read; members do see the effect.

## 7. Tests (backend)

- `agents-core`: default is empty; old policy JSON without `instructions` loads; 3,000 accepted and
  3,001 rejected with the field pointer; control characters rejected; whitespace-only stored empty.
- `build_system_prompt`: block present and placed between the capability lines and the agent prompt;
  absent when empty; `{{org_name}}` interpolated; precedence sentence present.
- Integration (`tests/it`): tenant A sets instructions, a chat turn's upstream request (stub LLM)
  contains them in the system message; tenant B's turn does not (tenancy). Agent test request
  contains them. The decision call's request does **not** contain them.
- Positive control and mutation proofs: (a) drop the insertion → chat test red; (b) read the
  policy without the tenant filter → tenancy test red; (c) send the block to the decision call → the
  "router never sees it" test red.

## 8. Out of scope

- Per-agent opt-out. If an agent may ignore them, they are not organization instructions.
- Several instruction sets by group or org unit. Possible later as `{applies_to}` rules on the same
  field; the single block covers the asked-for case.
- Member-visible text or a member-level "custom instructions" feature (separate design).
