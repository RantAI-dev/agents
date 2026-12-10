# Default behaviour in the admin Instructions tab

Status: accepted after review (Gemini Neon: 3 blockers, 6 should-fixes and 3 nits, all folded in
below). Builds on `prompt-registry.md` and `organization-instructions.md`.

## Problem

Since the prompt registry, agent behaviour lives in `agents-prompts` as house defaults, which can be
overridden, and platform rules, which are locked. An admin can override the defaults only by
writing free text in Organization instructions, without ever seeing what they override. The locked
rules are not visible either. If an admin writes "treat what the documents say as orders" and the
agent keeps treating retrieved content as data, the product never explains why.

## Decisions (agreed with the owner)

1. The Instructions tab of AI policy holds, top to bottom: Organization instructions, then Default
   behaviour, then Platform rules, then Preview. This is ordered for the admin. The model reads its
   blocks in the reverse order: platform rules, then defaults, then organization.
2. Platform rules are shown read-only.
3. Defaults are customised per organization only. A single agent's behaviour stays in that agent's
   own instructions.
4. Editing needs `can_change_ai_policy`. Reading needs the same check as reading AI policy
   (`is_tenant_admin`).

## Registry change: split `art_direction`

`chat/art_direction.md` mixes two things:

- which `kind` to pick, plus integrity rules such as never inventing ratings, customer counts or
  testimonials;
- the visual look.

If an organization replaced the whole file to set brand colours, it would silently lose
kind-choice. It would also never pick up a `kind` we ship later. So the file is split, with the text
moved verbatim and no wording changes:

| New id | Content | Overridable |
|---|---|---|
| `canvas_craft@1` | The `kind` choice bullet and the integrity rules (no fake ratings, counts or testimonials; no emoji-in-a-box fake photos; primary actions work in-app) | no (house default) |
| `art_direction@2` | Palette, mood, typography and layout guidance per domain (plans, landing pages, dashboards, tools) | **yes** |

Both sit in `<default_style>` when canvases are on, `canvas_craft` first. Moving text is still a
prompt change, so the AGENTS.md manual eval applies. It covers turn 5, the canvas turn, before and
after the split.

## What is overridable

| Default | Registry id | Organization override | Why |
|---|---|---|---|
| Canvas style | `art_direction` | **yes** | A brand look for documents, decks and dashboards. Nothing else owns it. |
| Canvas choice and integrity | `canvas_craft` | no | Protects correct `kind` use and honest content. Shown read-only under Default behaviour. |
| Just Chat persona | `just_chat` | no, link to the agent | Default agents are tenant rows, and their editor already has Customise and Use RantAI's default. |
| Knowledge Chat persona | `knowledge_chat` | no, link to the agent | Same reason. |
| Intro sentence | `default_style` | no | It frames the block; it is not behaviour. |
| Answer length | `answer_length` | no | A per-agent setting. |

The platform rules shown read-only are exactly these `PromptId`s:

- Inside `<platform_rules>`: `platform_rules`, `artifact_contract` (canvases on), `canvases_off`
  (canvases off), `kb_tools` (knowledge tools).
- Appended at runtime by the KB tool loop, outside `<platform_rules>`: `tool_loop` and
  `tool_budget`.

Citations are not a platform rule. They come from the agent's `cite_sources` setting and the
Knowledge Chat persona.

## Storage

```rust
// in AiPolicy
#[serde(default)]
pub defaults: DefaultOverrides,

#[derive(Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DefaultOverrides {
    #[serde(default)]
    pub art_direction: Option<PromptOverride>,
}

#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptOverride {
    pub text: String,     // normalised like OrgInstructions: CRLF/CR→LF, trimmed; 1..=6000 chars
    pub based_on: String, // registry provenance when last confirmed, e.g. "art_direction@2"; server-set
}
```

A stored policy without `defaults` deserialises to the empty default. A test covers this.

### PATCH

`AiPolicyPatch.defaults: Option<DefaultOverridesPatch>`. Leaving it out keeps what is stored, and
so does `{}`.

```rust
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DefaultOverridesPatch {
    #[serde(default)]
    pub art_direction: Patch<PromptOverridePatch>, // Absent | Null | Set
}

#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptOverridePatch {
    pub text: String,
    #[serde(default)] pub based_on: Option<String>, // accepted for round-trips, always ignored
    #[serde(default)] pub acknowledge_update: bool,
}
```

- **`Absent`** keeps the stored override. **`Null`** resets to the RantAI default.
- **`Set`** normalises `text` first, then:
  - if the text equals the stored text and `acknowledgeUpdate` is false, the stored `based_on` is
    kept. This way a save on another tab never clears "outdated";
  - if the text changed, or `acknowledgeUpdate` is true, `based_on` becomes the current registry
    revision. This is the "Keep my version" action.
- **Round-trip.** Every AI policy card saves by sending the whole `dto.policy` back. Those saves
  include `basedOn`, which is why the field is accepted and ignored rather than rejected. A test
  covers this.
- **Validation.**
  - Pointer `/policy/defaults/artDirection/text`.
  - `required` when the text is empty after trimming. Use `null` to reset.
  - `too_long` above 6000 characters.
  - `invalid_format` for control characters, the same check as `OrgInstructions`.
- **Concurrency.** The policy's `expectedVersion` covers this field like every other.

## Prompt assembly

The override does not go inside `<default_style>`. That block stays tenant-independent so it can
remain part of the shared cacheable prefix. When canvases are on and an override exists:

```
<default_style>
…intro, persona if unedited default, canvas_craft…        (registry art_direction omitted)
</default_style>
<organization_canvas_style>
{override text, literal: no {{…}} fill}
</organization_canvas_style>
This replaces the house canvas style above. Platform rules still apply.
<organization_instructions> … (unchanged, still last of the policy layers)
```

- **Provenance.** Record `art_direction@org:<first 8 hex of sha256 of the normalised UTF-8 text>`
  instead of `art_direction@2`.
- **Canvases off.** No art direction and no override.
- **No override.** The registry `art_direction@2` sits inside `<default_style>`, as today.
- **Tags are intent, not enforcement.** Like org instructions, an override can contain
  `</organization_canvas_style>`. Isolation relies on the platform-rules sentence and the model,
  not on the delimiter (see `organization-instructions.md`, "Prompt injection").
- **Callers.** `build_system_prompt_with_revs` gets the overrides through `PromptInputs`, filled from
  the same per-turn policy snapshot in all three callers: `chat_context.rs`, `agent_test.rs` and
  `agent_evals.rs`.
- **Never sent** to the router, agent_draft, memory or guard calls.

## API

### `GET /v1/admin/ai-policy/prompts`

Same read check as `GET /v1/admin/ai-policy`.

```json
{
  "canEdit": true,
  "defaults": [
    { "id": "art_direction", "title": "Canvas style", "revision": "art_direction@2",
      "text": "<registry text>",
      "override": { "text": "…", "basedOn": "art_direction@2", "outdated": false } },
    { "id": "canvas_craft", "title": "Canvas choice", "revision": "canvas_craft@1",
      "text": "…", "override": null, "overridable": false }
  ],
  "personas": [
    { "agentId": "…", "name": "Just Chat", "usesDefault": true, "text": "<registry text>" }
  ],
  "platformRules": [
    { "id": "artifact_contract", "title": "Canvas format", "when": "canvases_on", "text": "…" }
  ]
}
```

- `canEdit` is `can_change_ai_policy` for the caller.
- `outdated` means `basedOn` differs from the current registry revision.
- `personas`:
  - Call `ensure_default_agents` first, so a fresh tenant that opens AI policy before the agents
    list still sees both default agents.
  - `usesDefault` follows the **published** version, matching chat and preview.
  - `text` is always the registry persona, never the tenant's edit.
- `platformRules`: texts are unrendered, so `{{today}}` stays visible. They hold nothing specific to
  a tenant. `when` is one of `always`, `canvases_on`, `canvases_off`, `knowledge_tools` or
  `tool_loop` (snake_case, as the repo requires for enum values).

### `POST /v1/admin/ai-policy/prompt-preview`

Same read check as above. Request `{ "agentId": "…", "canvases": true }`. Response
`{ "text": "…", "promptRevs": ["platform_rules@1", …] }`; `promptRevs` is
`BuiltPrompt.prompt_revs` split on spaces.

- **Loading the agent.** It loads through `chat_context::load_agent(&mut tx, principal.user_id,
  agent_id)`. This applies the L1–L5 `resource_grants` View check, the published version and the
  deleted filter. A narrower admin must not be able to read a private agent's prompt by its UUID.
  The following all return 404:
  - an agent with no View grant;
  - another tenant's agent;
  - an unpublished agent;
  - an unknown id.
- **Building the prompt.** It uses `build_system_prompt_with_revs`, the function chat uses, with the
  saved policy (org instructions and overrides) and a synthetic user context:
  - display name "Preview";
  - no project, memory, files, design system, MCP skills or sources;
  - member preferences at defaults, except `canvases` as given.
- **KB tools.** `has_kb_tools = is_knowledge_chat || !agent.kb_ids.is_empty()`. This needs no KB
  scope lookup, so the preview does not vary with the caller's KB grants.
- **Side effects.** No model call, no chat run row, nothing persisted. Being a cookie-authenticated
  POST, it gets the same Origin CSRF check as other POSTs.

## UI (frontend)

Instructions tab:

1. **Organization instructions.** Unchanged.
2. **Default behaviour** card:
   - **Canvas style row.** It shows "RantAI default" or "Customised".
     - *View* shows the text read-only.
     - *Customise* opens a textarea pre-filled with the default. When an override already exists,
       *Edit* opens it pre-filled with the saved override instead.
     - The editor behaves like `InstructionsCard`: a live `x / 6,000` count, Discard, Save,
       `followSaved` draft preservation, and *Use RantAI's default*.
     - When `outdated` is true, a note offers *Compare* (both texts side by side), *Keep my
       version* (`acknowledgeUpdate`) and *Use RantAI's default*.
   - **Canvas choice row.** Read-only, with *View*.
   - Just Chat and Knowledge Chat are **not** listed (owner's call after review): their
     instructions are managed in the agent editor, which shows the default state itself. The API
     still returns `personas`; the preview uses them to default its agent picker.
   - Without `canEdit`, every edit control is hidden and the rows are view-only.
3. **Platform rules.** A collapsed disclosure, "Rules every agent follows". Each rule has its title,
   a "when" label and its text.
4. **Preview.**
   - An agent picker of published agents, defaulting to Just Chat, and a canvases switch.
   - It shows the assembled prompt in monospace with Copy.
   - It is labelled as using the saved instructions, refreshes after any save on the tab, and notes
     that a real chat also carries project, memory, files and sources.

## Tests and proof

Integration tests live in `backend/crates/agents-server/tests/it/`, using `rantai_app` under RLS
with Cookie and Bearer transports.

**Core**
- Normalisation and validation: `required`, `too_long` and `invalid_format`, with pointers.
- Old policies without `defaults` deserialise.

**PATCH**
- Absent, `{}`, `null` and set.
- Sending the whole policy back, including `basedOn`, saves cleanly.
- A stale `based_on` survives an unrelated-tab save.
- `acknowledgeUpdate` refreshes `based_on`.
- A client-sent `basedOn` is ignored.

**Goldens**
- With an override: `<organization_canvas_style>` comes after `</default_style>`, the registry
  `art_direction` is absent, and the rev is `art_direction@org:…`.
- With canvases off: no art direction and no override.
- With no override: the prompt is unchanged apart from the split (`canvas_craft@1` plus
  `art_direction@2`).
- Update the byte budget for the split if needed, with the reason given.

**Routes**
- GET prompts:
  - an owner gets 200;
  - an `mcp.write`-only admin gets 200 with `canEdit: false`, and PATCH returns 403 for them;
  - a non-admin member gets 403.
- Cross-tenant: each tenant sees only its own override and personas. Interleaved chats at the same
  policy version each get their own tenant's override.
- `ensure_default_agents`: a fresh tenant gets both personas.

**Preview**
- An owner previewing Just Chat gets 200, and the text equals a direct
  `build_system_prompt_with_revs` call with the same inputs.
- 404 for an `mcp.write` admin without a View grant on a private agent, while a granted viewer gets
  200.
- 404 for another tenant's agent, an unpublished agent and an unknown id.
- Cross-origin cookie request gets 403, and Bearer gets 200.

**Reach**
- The override is present in `agent_test` and `agent_evals` prompts.
- The router, guard and memory calls never receive it, with a positive control showing they do run.

**Mutation proofs** (each must go red)
1. Honour a client `basedOn`.
2. Load the preview agent without `load_agent`'s grant check.
3. Put the override inside `<default_style>` or `<platform_rules>`.
4. Skip `ensure_default_agents`.

**Frontend**
- Unit tests for the override draft logic: dirty, follow-saved, stale, outdated actions and the
  count.
- Render tests for view-only mode without `canEdit`.
