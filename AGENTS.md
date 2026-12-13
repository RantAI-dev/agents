# RantAI Agents v2 (`RantAI-dev/agents`)

Multi-tenant AI workspace platform: **100% Rust backend** (`backend/`, 13 vertical crates + `agents-server`/`agents-worker`/`agents-eval`) + **Vite / React 19 / TanStack Router + Bun static SPA** (`frontend/`, zero prod Node/Bun runtime; mobile-ready `packages/contracts` + DOM-free `packages/api-client`). One core codebase serves **RantAI Cloud (SaaS)** and **RantAI On-Premise / Enterprise** (`agents-billing` runtime-selected; `NoopBilling` on-prem).

Master blueprint: [docs/design/master-architecture-blueprint.md](docs/design/master-architecture-blueprint.md).

## Commands

| What | Command |
|---|---|
| Full verification gate (before any handoff) | `scripts/check.sh` (budget: 10 minutes) |
| Changed parts only (while iterating) | `scripts/check.sh --changed` (budget: 2 minutes) |
| Fast staged check (pre-commit) | `scripts/check.sh --staged` (budget: 15 seconds) |
| One Rust test | `(cd backend && cargo nextest run -p <crate> <test_name>)` |
| One Frontend test | `(cd frontend && bun test <path>)` |
| Regenerate error codes | `scripts/error-codes.sh --write` |
| Emit OpenAPI spec | `(cd backend && cargo run -q -p agents-server -- --emit-openapi > ../openapi.json)` |
| Start local PostgreSQL 18 + Redis | `docker compose up -d` |

## Where code lives

Dependencies point strictly downward; vertical crates never import each other directly (cross-domain calls go through `agents-runtime` ports).

- `backend/crates/agents-kernel/` — Branded UUID v7 IDs, generated `ErrorCode`, `Money`, `Clock`, `TenantTx` handle. Leaf crate; rarely changes.
- `backend/crates/agents-crypto/` — Envelope AES-256-GCM + AAD + KMS/Vault/File KEK.
- `backend/crates/agents-egress/` — SSRF DNS-pinning HTTP client (`net.rs`, `.no_proxy()`, `redirect::Policy::none()`).
- `backend/crates/agents-storage/` — Object store client (S3 SigV4 or a local directory), shared by `agents-server` and `agents-worker`. Never logs an object key: it ends in a file name.
- `backend/crates/agents-core/` — Pure zero-I/O domain logic: 5-layer authz, validation (`FieldError`), weighted tokens, prompt prefix order.
- `backend/crates/agents-db/` — `sqlx` pool, PostgreSQL 18 migrations, `TenantTx` (`set_config`), `app_tenant_id()`, `SECURITY DEFINER` pre-tenant lookups. The **only** crate allowed to hold `sqlx::PgPool`.
- `backend/crates/agents-{auth,llm,memory,mcp,kb,sandbox,prism,pipeline,billing}/` — Vertical domain crates owning their domain logic, `&mut TenantTx` store, and `utoipa_axum::OpenApiRouter`.
- `backend/crates/agents-runtime/` — Production AI harness (tool loop, JSON repair, 4-part deadlines, compaction, Auto routing, Redis Stream writer, `BillingPort`).
- `backend/crates/agents-telemetry/` — Nonblocking OTel SDK (`http-proto`), GenAI SemConv, allowlist processor, Incognito suppression. Imported by composition roots **only**.
- `backend/crates/agents-server/` — Composition root merging `OpenApiRouter`s, `--emit-openapi`, static SPA + `/s/{token}` OG shell.
- `backend/crates/agents-worker/` — Fair `SKIP LOCKED` async job runner + `rantai_maintenance` tasks.
- `backend/crates/agents-eval/` — Standalone PR replay & nightly live eval CLI (never depended on by `agents-server`).
- `frontend/packages/contracts/` — Generated `error-codes.ts` and `openapi-typescript` wire types. Imports nothing else.
- `frontend/packages/api-client/` — DOM-free typed client (`openapi-fetch`, injected `fetch`, zero `window`/`document`/`EventSource` — shared with future `apps/mobile`).
- `frontend/packages/ui/` — Web design system (`tokens.json`, components).
- `frontend/apps/web/` — Vite + React 19 + TanStack Router SPA (`features/*` → `routes/*`).
- `tests/contract/` — Planner-written acceptance & contract tests. Listed in `.agents/protected-paths`.

## Rules the gate enforces

`scripts/check.sh` and CI fail on these. A rule that exists only as a sentence here will be broken.

1. **Zero `unsafe` & strict Clippy** (`backend/Cargo.toml`): `unsafe_code = "forbid"`, `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `indexing_slicing`, `allow_attributes_without_reason`, `dbg_macro` = `"deny"`.
2. **Disallowed Rust types** (`backend/clippy.toml`): `chrono::NaiveDateTime` is forbidden everywhere (use `DateTime<Utc>`); `sqlx::PgPool` is forbidden outside `agents-db` (use `&mut TenantTx`).
3. **Banned crates & features** (`backend/deny.toml` + `scripts/check-rust-hygiene.sh`): `bcrypt`, `aes`, `cbc` are banned; `serde_json/preserve_order` is rejected workspace-wide.
4. **Telemetry & ID hygiene** (`scripts/check-rust-hygiene.sh`): every `#[instrument` must include `skip_all`; legacy parity strings (`NextAuth`, `Prisma`, `differences.md`) are forbidden in `backend/`.
5. **File size caps** (`scripts/file-size.sh`): 1,000 lines Rust (excluding inline `#[cfg(test)]`), 600 lines TypeScript. Zero baseline ratchets.
6. **Error codes & OpenAPI drift** (`scripts/error-codes.sh` + OpenAPI check): every API error code lives in `.agents/error-codes.tsv`; `openapi.json` must match `agents-server --emit-openapi`.
7. **Frontend boundaries** (`frontend/scripts/check-boundaries.ts`): `packages/contracts` → `packages/api-client` (DOM-free tsconfig) → `packages/ui` → `apps/web/features/*` → `apps/web/routes/*`.

## Conventions

The full list is [docs/conventions.md](docs/conventions.md); read it before adding an endpoint, error, log line, config variable, or table:

- Native routes live at `/v1/<plural-kebab-case>`. Every error response is `{ "error": { "code", "message", "requestId" } }`, built by one helper (`ApiError`).
- Every `code` is a row of `.agents/error-codes.tsv`. Add a row, run `scripts/error-codes.sh --write`. Never rename or remove a published row.
- No internal text in an API `message`: never pass `err.to_string()`, SQL, or upstream responses. Log them instead.
- Serde structs use `#[serde(rename_all = "camelCase", deny_unknown_fields)]` (never paired with `#[serde(flatten)]`). Enums use `#[serde(rename_all = "snake_case")]`.
- Times are RFC 3339 UTC with 3 decimals (`2026-11-11T08:30:00.000Z`) in `*At` fields; dates are `YYYY-MM-DD` in `*On` fields.
- Lists return `{ "data": [...], "nextCursor": ... }` with `id` tie-break, never a bare array.
- **Documented repo deviations:** (1) IDR money `{ "amount": 199000, "currency": "IDR" }` is whole rupiah (matching Midtrans); (2) private Prism previews use short-lived (≤5m) HMAC-signed URLs on the separate content origin; (3) `/v1/chat/completions` follows OpenAI wire protocol.
- Commit subject: `type(scope): summary`.
- **Prompt changes** (`backend/crates/agents-prompts/prompts/**`): editing text requires a new
  `rev` plus an appended row in `prompts/REVISIONS.tsv` (append-only; old rows are never
  rewritten), regenerating affected goldens under `backend/crates/agents-server/tests/golden/`
  with `UPDATE_GOLDEN=1`, and — per `docs/design/prompt-registry.md` §5 — reporting a manual run
  of the fixed turn set in `crates/agents-prompts/eval/turns.md` against a real model with
  before/after answers. Raising the prompt-budget constant in `chat_context.rs` is a reviewed
  edit with a reason.

## Working agreements

1. **Evidence, not claims.** "Green" means you ran `scripts/check.sh` after your last edit and can quote its last line. Anything you did not run is `not verified`.
2. **Never weaken a gate to get green.** No deleted or skipped tests, no suppression without a reason on the same line, no edits to anything in `.agents/protected-paths`. If a test is wrong, say so and stop.
3. **When the plan and the code disagree, do not pick a side silently.** Stop and report, or follow the code or contract test and list it under `DEVIATIONS` in your handoff.
4. **Stay in scope.** Change only the paths your task names. Everything else you noticed goes in the handoff.
5. **Proof depends on the change.** Logic or data: a test that failed before and passes now. Security/concurrency: prove the test fails when the guard is removed, then restore. Visual: before and after captures.
6. **Comments say why, or nothing.** One line for a constraint the code cannot show.
7. **Search before you write.** Reuse existing helpers; never copy-paste a second copy.
8. **No new dependency** without the owner's approval. Say why you need it in the handoff.
9. **Keep the gate fast.** Use shared `CARGO_TARGET_DIR` and `CARGO_BUILD_JOBS=4` on worker machines; never duplicate multi-GB target directories per worktree.

## Engineering & UI craft standards (no quick wins)

1. **Best architecture over fastest shortcut.** Never pick a quick win, band-aid, temporary shim, or shallow workaround when a clean, scalable, industry-standard solution exists. Before designing or writing code, research the canonical specification, RFC, framework primitive, or production pattern and build the durable solution from the start.
2. **Design for scale, tenancy, and failure from day one.** Every write path must handle concurrency, idempotency, retries, partial failure, and multi-tenant isolation properly. Never ship hardcoded fixtures, dead controls, local-only state pretending to persist, or silent error swallowing.
3. **Design for real users, not internal schemas.** Primary product flows must be effortless and self-configuring. Never dump internal mechanics (raw hashes, manual OAuth URLs, raw JSON editors, debug toggles) onto the default surface — use clean progressive disclosure so advanced controls stay accessible without cluttering the main flow.
4. **Surface real trade-offs instead of cutting corners.** If the right solution requires an extra migration, protocol discovery, or refactor, build the right solution. If a genuine product or dependency decision blocks it, state the trade-off and ask the owner — never quietly downgrade to a hack.
5. **Anti-slop UI is mandatory.** Before creating or modifying any UI page, modal, or component:
   - Load the `impeccable` skill (`~/.agents/skills/impeccable/SKILL.md`, plus `reference/craft-floor.md` immediately before editing), alongside `frontend-design` and `web-design-guidelines` for new surfaces.
   - Run the deterministic anti-slop detector (`~/.agents/skills/impeccable/scripts/impeccable detect <target>`) on touched frontend files and fix real findings before calling UI work done.
   - Reject AI-slop defaults: nested cards inside cards, repetitive icon-tile + heading + blurb card grids, redundant eyebrows/kickers above headings, badge soup, unstyled form walls, cramped spacing, and generic copy. Every surface must show deliberate visual hierarchy, breathing room, restrained elevation, and complete empty/loading/error/success states.

## Traps

- **RLS bypass traps:** Never connect as `rantai_migrator` or `postgres` in app/test queries — always run tenant queries on `rantai_app` (`NOSUPERUSER NOBYPASSRLS`) inside `TenantTx`, and verify **both** `USING` and `WITH CHECK` policies on a single pooled connection switching tenants.
- **`serde(flatten)` + `deny_unknown_fields`:** Never combine them in serde structs — it silently breaks deserialization.
- **`#[instrument]` leaks:** Always write `#[instrument(skip_all)]` and allowlist only opaque UUIDs / low-cardinality labels. Never log prompts, tool arguments, tokens, or raw upstream errors.
- **WSL / non-login shells:** Ensure `$HOME/.cargo/bin:$HOME/.bun/bin` is on `PATH` when invoking builds on remote workers.

## Roles

- Long-lived thread connected to the tracker: **desk** (`desk` skill).
- Given a brief by the lead: **worker**. Follow the brief strictly and end with the standard handoff (`STATUS`, `CHECK`, `COMMITS`, `FILES`, `DEVIATIONS`, `NOT VERIFIED`, `NOTES FOR REVIEWER`).
- Planning, delegating, or reviewing a feature: **lead** (`orchestrate` skill).
