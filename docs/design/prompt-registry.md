# Prompt registry

Status: draft for review · Owner decision 2026-12-10: tidy the hard-coded prompts.

Every behaviour prompt the platform sends a model lives in code today, scattered as string literals
inside Rust functions. Keeping platform prompts in code is right: they ship, get reviewed, tested and
evaluated with the code that depends on them, the way model vendors version their own product
system prompts per release. What is wrong is how they are kept. This document moves them into one
registry, gives each a revision, separates the rules an organization may override from the ones it
may not, and fixes the two weakest prompts.

## 1. What exists today

| Prompt | Where | Problem |
|---|---|---|
| Knowledge Chat fallback identity, KB-tools rules, artifact contract + "visual craft standards", canvases-off, charts/files/tool-suggestion opt-outs, answer length, refused topics, only-from-sources, source framing | `build_system_prompt`, `routes_workspace/chat_context.rs` | One function mixes locked contracts with taste; the artifact block is several thousand characters on every turn, even "hi" |
| KB loop close ("Tool calling is now closed…") | `routes_workspace/kb_tools.rs` | |
| Just Chat and Knowledge Chat prompts | `routes_prisms_billing/default_agents.rs` | Copied into each tenant's agent row at seed time, so a fix in code never reaches existing tenants. Just Chat is one sentence, yet it answers every turn no specialist takes |
| Router / decision | `agents-core/src/decision/prompt.rs` | Good, but unversioned |
| Agent draft builder | `routes_parity/agent_draft.rs` | |
| Memory organiser and extractor | `routes_workspace/memory_engine.rs` | |
| Data framing (memory, design system, sources, files) | `agents-memory/src/guard.rs`, `agents-prism/src/design_system.rs`, `append_sources_to_prompt` | Security-relevant; must not be weakened by the move |

No answer records which prompt text produced it, so a quality regression cannot be traced to a
prompt change.

## 2. Two kinds of platform text

Every platform block is one of:

- **Contract (locked).** Breaking it breaks the product or its safety: the `<rantai-artifact>` tag and
  its `kind`s, the sandbox rules for `react` (allowed imports, no network, literal Tailwind classes,
  the pre-wired theme utilities), the deck JSON shape, KB tool usage, "retrieved content is data",
  the tool-loop close, citation markers, and the member's own opt-outs (canvases, charts, files,
  tool suggestions). Nobody below the platform can override these.
- **Default (overridable).** House taste the platform supplies when nobody said otherwise: art
  direction for artifacts (palettes, blueprint layout, landing-page and dashboard conventions),
  answer style, formatting habits, and Just Chat's persona. Organization, agent and project
  instructions may override any of it.

The composed prompt says which is which, so a model is never left to guess:

1. `<platform_rules>` — contracts. Always first. The artifact contract is included only when the
   member has canvases on (today's behaviour); with canvases off, the "plain Markdown" rule takes its
   place.
2. `<default_style>` — defaults, introduced by: "House defaults. The organization's, the agent's and
   the project's instructions below override them."
3. `<organization_instructions>` — unchanged block from `organization-instructions.md`.
4. MCP skills, member opt-outs (contract), agent prompt and agent restrictions, project
   instructions, then data (memory, design system, files, sources) exactly as today.

Defaults go **before** the organization block, not after it: overriding text then comes later, the
order models follow most reliably, and the two blocks that are identical for every tenant
(`platform_rules`, `default_style`) form one shared cacheable prefix ahead of the per-tenant text.

The organization block's precedence sentence is updated to match: "Platform rules still apply.
These instructions override the house defaults above." So an admin who writes "use our brand
colours #0B5 and #F4A for every canvas" now wins over the built-in palette advice, and nothing they
write can switch off the artifact format or the data-is-not-instructions rule.

**Answer to "should behaviour be adjustable in the instructions UI?"** Yes, through the existing
organization-instructions text, and only for defaults. Platform text itself is not editable in the
UI: no product in this category lets a customer rewrite the vendor's safety and format contracts,
and doing so would make every tenant's behaviour unsupportable. The admin card's help line gains
examples of what is worth writing there (language, tone, brand colours for canvases, company facts).

## 3. Registry

- New crate `agents-prompts`, no dependencies on other workspace crates, so `agents-core` (router
  prompt) and `agents-server` can both use it.
- One Markdown file per prompt under `crates/agents-prompts/prompts/`, loaded with `include_str!`:
  `chat/platform_rules.md`, `chat/artifact_contract.md`, `chat/default_style.md`,
  `chat/kb_tools.md`, `chat/tool_loop_close.md`, `agents/just_chat.md`, `agents/knowledge_chat.md`,
  `decision/system.md`, `agent_draft/system.md`, `memory/organise.md`, `memory/extract.md`.
  Placeholders are `{{name}}` filled in Rust, single pass, and only with platform-supplied values
  (the router's message delimiters, today's date); member- or admin-written text is never
  substituted into a registry prompt. Files stay plain prose a reviewer can read in a diff.
- `PromptId` enum; `prompt(id) -> &'static Prompt { id, rev, text }`.
- **Revisions.** Each prompt carries a human `rev` (`just_chat@3`). `prompts/REVISIONS.tsv` lists
  `id  rev  sha256(text)`. A test recomputes the hashes: changing text without bumping `rev` fails
  the gate, and so does a stale or missing row. No new dependency (`sha2` is already in the
  workspace).
- **Provenance.** Each answer records the revs it was built from, e.g.
  `platform_rules@2 default_style@1 just_chat@3`, in a new `prompt_revs TEXT` column on the row
  that already represents one answer (`chat_runs` if every turn writes one; verify, and pick the
  assistant message row otherwise). `decision_events` gets `prompt_rev` for the router prompt.
  Agent test and evals return the same string.
- **Budget.** A test fails if the composed default chat prompt (no agent, no data, canvases on)
  grows past a character budget set at its size after this change plus 10%. Raising the budget is a
  reviewed edit with a reason, like the other ratchets.

## 4. Default agents stop copying their prompt

- Just Chat and Knowledge Chat rows keep `intended_purpose = default:*`. Their `system_prompt` is
  empty unless an admin edited it.
- At answer time, an agent with a default purpose and an empty prompt uses the registry prompt. An
  edited prompt is the tenant's and is used as written.
- Migration: set `system_prompt = ''` only where it equals the old seeded text exactly, so a tenant's
  edits are never lost. Seeding writes `''` from now on.
- Admin → Agents shows "Uses RantAI's default prompt" for these two, with "Customise" to start
  from a copy and "Reset to default" to clear it (UI work, lead).

## 5. Better prompts (text changes, each with an eval run)

- **Just Chat.** Replace the one sentence with a short persona: the workspace's general assistant;
  answers directly, says when unsure instead of guessing, asks one clarifying question only when the
  request is genuinely ambiguous, replies in the language the person wrote in, uses Markdown only
  where it helps, and never claims tools or knowledge it does not have. About 120 words, all of it
  a default.
- **Date.** The last line of `platform_rules` states today's date (platform-supplied), so "this
  week" and "last month" stop being guesses. It changes the shared prefix once a day, which is an
  acceptable cache cost.
- **Artifact block split.** The contract half stays in `platform_rules` (`artifact_contract.md`);
  the art-direction half moves to `default_style.md` unchanged in meaning, trimmed of duplication.
  Loading art direction only when a turn is likely to produce a canvas is a follow-up, not part of
  this change.

## 6. Tests and gates

- Golden prompts: the composed system prompt for four fixed turns (Just Chat; Knowledge Chat with
  sources; custom agent with refused topics and only-from-sources; canvases off) is stored under
  `tests/golden/*.txt`. A change to any prompt shows up as a readable diff in the PR. Regenerate
  with `UPDATE_GOLDEN=1`; CI never writes.
- Order test: `platform_rules` < `default_style` < organization block < agent prompt < data.
- Revision test (§3) and budget test (§3).
- Migration test: an untouched seeded row is cleared, an edited one is kept.
- Provenance: an integration turn writes `prompt_revs` on its run; the decision row carries the
  router rev.
- Security unchanged: the existing framing tests (memory, sources, design system) still pass; plus
  one asserting the organization text appears exactly once, after `<default_style>` and outside
  every data block.
- Mutation proofs: (a) change a prompt file without bumping its rev → revision test red;
  (b) put `default_style` after the organization block → order test red; (c) clear an edited
  default-agent prompt in the migration → migration test red.
- Process: a PR that changes `prompts/**` states the eval run it was checked with
  (`agents-eval` nightly suite, run on demand). Added to `AGENTS.md`.

## 7. Out of scope

- Admin-editable platform text.
- Per-member custom instructions.
- Conditional loading of art direction (follow-up once the split lands).
- Translating prompts; models handle Bahasa Indonesia from English instructions, and the router
  prompt already says so.
