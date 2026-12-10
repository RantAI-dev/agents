# Default behaviour in the admin Instructions tab

Status: proposed. Builds on `prompt-registry.md` (house defaults vs locked platform rules) and
`organization-instructions.md`.

## Problem

Since the prompt registry, agent behaviour lives in `agents-prompts` as house defaults
(overridable) and platform rules (locked). An admin can override the defaults only by writing free
text in Organization instructions, without ever seeing what they override. They also cannot see the
locked rules, so "why does it ignore my instruction to drop citations?" has no answer in the
product.

## Decisions (agreed with the owner)

1. The Instructions tab of AI policy holds, top to bottom, in the order the model reads them:
   Organization instructions → Default behaviour → Platform rules → Preview.
2. Platform rules are shown read-only.
3. Defaults are customised per organization only. A single agent's behaviour stays in that agent's
   own instructions.
4. Editing needs the same permission as editing AI policy; reading, the same as reading it.

## What is overridable

Only defaults that are organization-wide and not already owned by something else:

| Default | Registry id | Org override | Why |
|---|---|---|---|
| Canvas style (kind choice + art direction) | `art_direction` | **yes** | Brand look of documents, decks, dashboards. Nothing else owns it. |
| Just Chat persona | `just_chat` | no: link to the agent | Default agents are tenant rows; the agent editor already has Customise / Use RantAI's default. A second override would be two sources of truth. |
| Knowledge Chat persona | `knowledge_chat` | no: link to the agent | Same. |
| Intro sentence | `default_style` | no | Structural framing, not behaviour. |
| Answer length | `answer_length` | no | Per-agent setting, already in the agent editor. |

Everything in `<platform_rules>` (artifact contract, KB tools, canvases-off, date line, tool loop and
budget, "data, not instructions", citations) stays locked and is only displayed.

## Storage

`AiPolicy` gains

```rust
#[serde(default)]
pub defaults: DefaultOverrides,

pub struct DefaultOverrides {
    pub art_direction: Option<PromptOverride>,
}

pub struct PromptOverride {
    pub text: String,       // normalised like OrgInstructions (CRLF→LF, trimmed), 1..=6000 chars
    pub based_on: String,   // registry provenance when saved, e.g. "art_direction@1"; server-set
}
```

- `AiPolicyPatch.defaults` follows the `instructions` rule: absent keeps what is stored.
  `{"artDirection": null}` resets to the RantAI default. `{"artDirection": {"text": …}}` sets it.
- `based_on` is always stamped by the server from the current registry revision when the text
  changes; a client value is ignored. It lets the UI say "RantAI has updated this default since
  you customised it".
- Validation pointer `/defaults/artDirection/text`, codes `too_long` / `invalid_format` (empty
  after normalisation is `invalid_format`; use `null` to reset).
- Policy optimistic concurrency (`expectedVersion`) covers it like every other policy field.

## Prompt assembly

In `build_system_prompt_with_revs`, when canvases are on:

- with an override, `<default_style>` carries the override text **literally** (no `{{…}}` fill,
  same as org instructions), and provenance records `art_direction@org:<first 8 hex of sha256>`;
- without one, the registry text and `art_direction@N` as today.

Nothing else moves. The override stays below `<platform_rules>` and above
`<organization_instructions>`, so the existing "Platform rules still apply" sentence still governs
it, and organization instructions can still override it. With canvases off the override is unused.
The org override is never sent to the router, agent_draft, memory or guard calls.

## API

### `GET /v1/admin/ai-policy/prompts` (read AI policy permission)

```json
{
  "defaults": [{
    "id": "art_direction",
    "title": "Canvas style",
    "revision": "art_direction@1",
    "text": "<registry text>",
    "override": { "text": "…", "basedOn": "art_direction@1", "outdated": false } | null
  }],
  "personas": [{ "agentId": "…", "name": "Just Chat", "usesDefault": true, "text": "<registry text>" }],
  "platformRules": [{ "id": "artifact_contract", "title": "Canvas format", "when": "canvasesOn", "text": "…" }]
}
```

- `outdated` = `basedOn` differs from the current revision.
- `personas` lists the tenant's seeded default agents only, read under the tenant's RLS.
- Platform rule texts are returned unrendered, with placeholders such as `{{today}}` left visible.
  They hold nothing tenant-specific.
- `when`: `always` | `canvasesOn` | `canvasesOff` | `knowledgeTools` | `toolLoop`.

### `POST /v1/admin/ai-policy/prompt-preview` (read AI policy permission)

Request `{ "agentId": "…", "canvases": true }`. Response `{ "text": "…", "promptRevs": [...] }`.

- Builds with the **published** version of the agent, through the same
  `build_system_prompt_with_revs` used by chat. A copy would drift.
- Uses a synthetic user context: display name "Preview", no project, memory, files, design
  system, MCP skills or sources, member preferences at defaults, and `canvases` as given.
- The agent is loaded through the tenant transaction. Another tenant's agent, or one that does not
  exist, returns 404.
- No model call, no chat run row, and nothing is persisted.

Both routes get rows in the tenancy cases with owner positive controls.

## UI (frontend)

Instructions tab:

1. **Organization instructions**: unchanged.
2. **Default behaviour** card:
   - **Canvas style row.** It shows "RantAI default" or "Customised". *View* shows the text
     read-only. *Customise* opens a textarea pre-filled with the current default, then *Save* and
     *Use RantAI's default*. When `outdated` is true, a note says RantAI has updated the default
     since the override was saved, with a *Compare* option that shows both texts.
   - **Persona rows** (Just Chat, Knowledge Chat): status plus an *Edit agent* link to the agent
     editor's General tab.
3. **Platform rules**: collapsed disclosure "Rules every agent follows", listing each rule with
   its title, a "when" label and its text.
4. **Preview**: an agent picker and a canvases switch. It shows the assembled prompt in monospace
   with a Copy button.

## Tests and proof

- **Core:** normalisation and validation of `PromptOverride`, and that a client cannot set
  `based_on` because the server overwrites it.
- **Assembly goldens:**
  - with an override, the text appears in `<default_style>` and the rev is `art_direction@org:…`;
  - with canvases off, there is no art direction at all;
  - with no override, nothing changes from today.
- **Integration:**
  - PATCH keep, set and reset semantics;
  - `outdated` flips when `based_on` is stale (seed a stale value directly);
  - the preview returns the same text chat would build for that agent (compare with
    `build_system_prompt_with_revs` inputs);
  - preview of another tenant's agent returns 404, with the owner positive control returning 200;
  - a member without policy read permission gets 403 on both routes.
- **Mutation proofs:**
  - accept a client-sent `based_on` and the test goes red;
  - drop the tenant filter in the preview agent load and the test goes red;
  - insert the override into `<platform_rules>` instead and the golden goes red.
