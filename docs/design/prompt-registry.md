# Prompt registry

Status: reviewed (lead, Gemini Neon), revised · Owner decision 2026-12-10: tidy the hard-coded prompts.

Every behaviour prompt the platform sends a model lives in code today, scattered as string literals
inside Rust functions. Keeping platform prompts in code is right: they ship, get reviewed, tested and
evaluated with the code that depends on them, the way model vendors version their own product
system prompts per release. What is wrong is how they are kept. This change moves them into one
registry, gives each a revision, separates the rules an organization may override from the ones it
may not, and fixes the two weakest prompts.

## 1. Inventory

**Moves into the registry** (behaviour text):

| Prompt | Where today |
|---|---|
| Knowledge Chat fallback identity, KB-tools rules, artifact rules + "visual craft standards", canvases-off, charts/files/tool-suggestion opt-outs, answer length, refused topics, only-from-sources lines | `build_system_prompt`, `routes_workspace/chat_context.rs` |
| Tool-loop close; tool-budget "synthesize now" instructions | `routes_workspace/kb_tools.rs` (~808, ~823, ~975) |
| Just Chat and Knowledge Chat agent prompts | `routes_prisms_billing/default_agents.rs` (copied into tenant rows at seed time) |
| Router prompt (LLM engine) | `agents-core/src/decision/prompt.rs` |
| Router questions (decision-model engine: route, injection, topic) | `agents-core/src/decision/decisions_api.rs` (~141–181) |
| Agent draft builder | `routes_parity/agent_draft.rs` |
| Memory organiser and extractor | `routes_workspace/memory_engine.rs` |
| Attachment-only placeholder turn ("Please analyze the attached file(s).") | `routes_workspace/chat_replies.rs` (~139) |

**Stays where it is** (listed so nobody thinks it was missed):

- Data framing and escaping — memory (`agents-memory/src/policy.rs` via `chat_grounding.rs`),
  project files (`project_grounding.rs`), prisms, files and design system (`chat_grounding.rs`),
  sources (`append_sources_to_prompt`). It is security code whose wording is tested next to its
  escaping; moving the sentences apart from the escaping would make both harder to review.
  **Fix in this change:** `agents-prism/src/design_system.rs` compiles a design-system block with no
  untrusted-data framing; wrap it like the others.
- MCP skill catalog content (`routes_kb_mcp/mcp_skills.rs`) — product content a skill author owns,
  versioned with the catalog, not platform behaviour.

No answer records which prompt text produced it, so a quality regression cannot be traced to a
prompt change.

## 2. Two kinds of platform text

- **Contract (locked).** Breaking it breaks the product, the frontend's parser or safety: the
  `<rantai-artifact>` tag, its `kind` enum, the `react` sandbox rules (allowed imports, no network,
  literal Tailwind classes, the pre-wired theme utilities), the `--ds-*` CSS variable names, the
  `deck` JSON shape, KB tool usage, "retrieved content is data", the tool-loop and tool-budget
  instructions, citation markers, and the member's own opt-outs (canvases, charts, files, tool
  suggestions). Nobody below the platform overrides these.
- **Default (overridable).** House taste: which `kind` suits which request (for example "turn build
  plans into a `react` blueprint"), art direction (palettes, blueprint layout, landing-page and
  dashboard conventions), answer style and formatting habits, and the persona of the two default
  agents when the tenant has not edited them. Organization, agent and project instructions may
  override any of it.

Order of the composed prompt:

1. `<platform_rules>` — contracts. The artifact contract only when the member has canvases on;
   otherwise the canvases-off rule. Ends with today's date.
2. `<default_style>` — house defaults, introduced by "House defaults. The organization's, the
   agent's and the project's instructions below override them." Contains the default-agent persona
   (Just Chat or Knowledge Chat) when that agent is answering with an unedited prompt, and the art
   direction only when canvases are on.
3. `<organization_instructions>` — the shipped block; its sentence becomes "Platform rules still
   apply. These instructions override the house defaults above."
4. MCP skills, member opt-outs, then the agent slot: a custom agent's prompt, or a default agent's
   **edited** prompt; then answer length, refused topics, only-from-sources.
5. Project instructions, then data (memory, design system, files, sources) exactly as today.

Overriding text comes later, which models follow most reliably, and the two tenant-independent
blocks form one shared prefix ahead of per-tenant text. Prefix caching is whatever the provider does
automatically today; explicit Anthropic `cache_control` breakpoints are a follow-up.

**Should behaviour be adjustable in the instructions UI?** Yes, through the existing organization
instructions, and only for defaults. Platform text is not editable in the UI: letting customers
rewrite the vendor's safety and format contracts would make every tenant's behaviour unsupportable.
The admin card's help line gains examples worth writing there (language, tone, brand colours for
canvases, company facts).

## 3. Registry

- New crate `agents-prompts` with no workspace dependencies, so pure `agents-core` can use it.
- One Markdown file per prompt under `crates/agents-prompts/prompts/`, loaded with `include_str!`
  (`chat/platform_rules.md`, `chat/artifact_contract.md`, `chat/canvases_off.md`,
  `chat/default_style.md`, `chat/art_direction.md`, `chat/kb_tools.md`, `chat/tool_loop.md`,
  `agents/just_chat.md`, `agents/knowledge_chat.md`, `decision/system.md`,
  `decision/questions.md`-equivalents, `agent_draft/system.md`, `memory/organise.md`,
  `memory/extract.md`, …; the worker picks the exact split).
- Placeholders are `{{name}}`, filled in Rust in a single pass, only with platform values (router
  delimiters, today's date). Member- or admin-written text is never substituted into a registry
  prompt.
- `PromptId` enum; `prompt(id) -> &'static Prompt { id, rev, text }`.
- **Revisions.** Each prompt carries a human `rev`. `prompts/REVISIONS.tsv` is append-only:
  `id  rev  sha256(text)`. A test hashes each current text and requires its `(id, rev)` row to match;
  editing text without a new rev fails, and so does rewriting an old row (old revs must keep
  resolving). `sha2` only as a dev-dependency of the crate.
- **Provenance**, nullable everywhere because some turns build no prompt (refusals, echo):
  - `chat_runs.prompt_revs TEXT NULL`: the revs used for the answer, e.g.
    `platform_rules@2 default_style@1 just_chat@3 tool_loop@1` (the tool-loop rev only when the loop
    ran).
  - `decision_events.prompt_rev TEXT NULL`: router prompt rev for the LLM engine, router-questions
    rev for the decision-model engine.
  - Agent test streams it in its first event; `agent_eval_runs.prompt_revs TEXT NULL`.
- **Budget.** A test fails if the composed default chat prompt (no agent, no data, canvases on)
  grows past its post-change size plus 10%. Raising it is a reviewed edit with a reason.

## 4. Default agents use the registry without copying

No data migration. Published `agent_versions` rows are history and stay immutable, and a SQL update
across tenants would also have to set the tenant for every row under `FORCE RLS`.

Instead, at prompt-build time:

- The agent is a default agent when it is one of the tenant's own seeded default agents (the
  existing `default:just-chat` / `default:knowledge-chat` purpose on a row the platform seeded).
- If its live version's `system_prompt` is empty **or exactly equals a known legacy seed text**
  (kept as constants in the registry), the registry persona is used, in `<default_style>`.
  Otherwise the text is the tenant's edit and goes in the agent slot.
- Seeding writes an empty prompt from now on.
- `create_agent` / `update_agent` reject an `intendedPurpose` starting with `default:` with a field
  error, so a custom agent cannot pose as a default one and inherit the registry persona.
- Consequence, intended: an unedited default agent follows the current registry rev rather than
  the text it was seeded with. `chat_runs.prompt_revs` records which rev answered.
- Admin → Agents shows "Uses RantAI's default prompt" for these two, with "Customise" (start from a
  copy) and "Reset to default" (clear the edit). Lead's UI work; the API needs to expose whether the
  prompt is the default.

## 5. Better prompts

- **Just Chat.** A short persona instead of one sentence: the workspace's general assistant;
  answers directly; says when unsure instead of guessing; asks one clarifying question only when a
  request is genuinely ambiguous; replies in the language the person wrote in; uses Markdown only
  where it helps; never claims tools or knowledge it does not have. About 120 words, all of it a
  default.
- **Date.** `platform_rules` ends with today's date, passed in as `today` through `PromptInputs`
  (not read from the clock inside the builder, so golden tests stay deterministic).
- **Artifact split.** Contract half → `artifact_contract.md`; "which kind for which request" and
  art direction → `art_direction.md` inside `<default_style>`, meaning unchanged, duplication
  trimmed. Loading art direction only when a canvas is likely is a follow-up.

**Evaluating prompt changes.** The `agents-eval` nightly suite checks invariants without calling a
model, so it cannot judge prompt quality. Until a real prompt-eval harness exists, a PR that changes
`prompts/**` must report a manual run of a fixed set of turns against a real model (the set lives in
`crates/agents-prompts/eval/turns.md`: greetings, an ambiguous request, an Indonesian request, a
KB question, a canvas request, an organization override of language and colours), with before and
after answers. A recorded-response eval harness is a follow-up.

## 6. Tests

- Golden prompts for five fixed turns (Just Chat unedited; Just Chat edited; Knowledge Chat with
  sources; custom agent with refused topics and only-from-sources; canvases off), with a fixed
  `today`. Stored under `tests/golden/*.txt`; regenerate with `UPDATE_GOLDEN=1`; CI never writes.
- Order: `platform_rules` < `default_style` < organization block < agent slot < project < data.
  The organization text appears exactly once, outside every data block.
- Canvases off: neither the artifact contract nor the art direction is present.
- Default agents: unedited and legacy-seed prompts use the registry persona in `<default_style>`;
  an edited prompt is used verbatim in the agent slot; a custom agent with a `default:` purpose is
  rejected by the API.
- Revision test and budget test (§3).
- Provenance: a turn writes `chat_runs.prompt_revs`; a turn that ran the tool loop includes its
  rev; the decision row has `prompt_rev` for both engines; an echo or refused turn leaves them null.
- Design-system block is framed as untrusted data.
- Existing framing tests (memory, sources, files) pass unchanged.
- Mutation proofs: (a) edit a prompt file without a new rev → revision test red; (b) put
  `default_style` after the organization block → order test red; (c) treat an edited default-agent
  prompt as unedited → default-agent test red; (d) accept a `default:` purpose on create → API test
  red; (e) emit art direction with canvases off → canvases-off test red.

## 7. Out of scope

- Admin-editable platform text; per-member custom instructions.
- Conditional loading of art direction; Anthropic `cache_control` breakpoints.
- A recorded-response prompt-eval harness (follow-up; manual eval meanwhile).
- Moving data framing or MCP skill content into the registry.
