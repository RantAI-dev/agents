# RantAI Agents v2 — Comprehensive Master Architecture Blueprint (v2.1 Final Audited)

Date: 2026-11-28  
Status: **Final Audited Implementation Contract**  
Audited by: Lead Architect + Two Independent Rounds by **Claude Opus 5.5 (effort `high`)** and **Codex GPT-6.2 Astra (`reasoningEffort: high`)**  
Stack: **100% Rust Backend** (selective leaf harvest from `RantAI-Agents/rust/` + `enterprise/`) + **Fresh Vite / React 19 / TanStack Router + Bun SPA** + **Mobile-Ready Expo (`apps/mobile`)** — one core codebase for **RantAI Cloud (SaaS)** and **RantAI On-Premise / Enterprise**, built under **RantAI Engineering Guidelines**.

Supersedes earlier incremental/strangler docs (`identity-and-access.md`, `unified-workspace.md`, `artifacts-research.md`, `platform-architecture-plan.md`, `prism-quality-research.md`, `memory-and-personalization.md`, `settings-architecture.md`, `models-and-usage-plan.md`).

---

## 1. High-Level System Architecture

```mermaid
flowchart LR
  subgraph Clients["Clients (Shared packages/contracts + api-client + tokens.json)"]
    Web["Web SPA\nVite · React 19 · TanStack\n(__Host- Cookie Auth)"]
    Mobile["Mobile App (M6)\nExpo React Native\n(Bearer rsa_ + Rotating rsr_)"]
    ExtAPI["External Callers\n/v1/chat/completions & WS\n(AgentApiKey)"]
  end

  subgraph Edge["Edge & Content Isolation"]
    ContentHost["Separate Content Origin\nCloud: rantaiusercontent.com\nOn-Prem: uc.company.corp\nCSP: sandbox allow-scripts"]
  end

  subgraph Rust["Rust Backend (agents-server + agents-worker)"]
    Auth["agents-auth\nOIDC · SAML · Passkey\nSession Families · CSRF"]
    Core["agents-core + agents-kernel\n5-Layer Authz · Weighted Tokens\nPure Validation · ErrorCode"]
    Runtime["agents-runtime (AI Harness)\nTool Loop · JSON Repair · Compaction\nAuto Routing · Cancel/Deadlines"]
    Domains["Vertical Domain Crates\nmemory · mcp · kb · prism\npipeline · llm · billing (runtime)"]
    Guard["agents-egress & agents-crypto\nDNS-Pin SSRF · Envelope AES-GCM"]
    OTel["agents-telemetry\nNonblocking OTLP gen_ai.*\nAllowlist · Incognito Suppress"]
  end

  subgraph Infra["Data, Execution & Optional Observability"]
    PG[("PostgreSQL 18 + pgvector 0.8\nFORCE RLS · TenantTx set_config\nusage_events · audit_events")]
    Redis[("Redis\nStreams (SSE Replay)\nLua Weekly Limiter · Cache")]
    S3[("S3 / MinIO\nPrism Manifests\nFiles · Exports")]
    Sandbox["CubeSandbox (RustVMM+KVM)\nor gVisor Fallback\nChromium Guard · LibreOffice"]
    Upstreams["LLMs & Tools\nCloud: MiniMax + OpenRouter\nOn-Prem: BYOK / vLLM / Native MCP"]
    Obs["Optional OTLP Collector\nOpenLIT / Langfuse / Tempo\n(Zero Hard Dependency)"]
  end

  Web --> Auth
  Mobile --> Auth
  ExtAPI --> Auth
  Web -. "MessageChannel + Nonce" .- ContentHost
  Mobile -. "Ephemeral WebView (Signed URL)" .- ContentHost
  Auth --> Core --> Runtime --> Domains
  Domains --> Guard --> Upstreams
  Domains --> PG
  Runtime --> Redis
  Domains --> S3
  Domains --> Sandbox
  ContentHost --> S3
  OTel -. "Best-Effort Drop-on-Full" .-> Obs
```

---

## 2. Product Scope & Explicit Non-Goals

### Core Surfaces
1. **Workspace (`/`)** — Calm, jargon-free SPA with Claude-proportioned sidebar (RantAI's 6 primary menus: `Search`, `Projects`, `Agents`, `Prisms` [includes `Design systems`], `Tools`, `Knowledge` + flat `Recents ▾` at bottom + clean user pill/popover), top-right **Incognito Mode** toggle, centered 8-tab **Settings modal** (`Account`, `Billing` [Cloud], `Usage`, `Appearance`, `Personalization`, `Capabilities`, `Notifications`, `Privacy` + `API keys ↗`), and `Auto` Agent routing.
2. **Admin Console (`/admin`)** — Dedicated governance surface (`Overview & Usage Forecast`, `People & Teams`, `Roles & Feature Access` + *Check access*, `Tools & MCP Governance`, `SSO & Security`, `Audit Log`, and `Billing` [Cloud] / `Models & Infra` [On-Premise]).
3. **External Agent APIs** — OpenAI-compatible `POST /v1/chat/completions` (strictly OpenAI wire/error protocol) and server-to-server WebSocket `GET /v1/agents/{id}/ws` (`AgentApiKey` in `Authorization` header; browser WS uses short-lived tickets).

### Explicit Non-Goals (Dropped Permanently — Never Build)
- ❌ Digital Employees (`EmployeeGroup`, Docker runtime orchestrator) — replaced by **Agent-Native Pipelines** inside `Agent`.
- ❌ Customer-service Channels & Live-Chat Handoff (WhatsApp desk, website widget queue, Salesforce live handoff).
- ❌ Standalone drag-and-drop Workflow canvas or standalone Media Library silo — Pipelines live inside `Agent`; Media tools live inside `Tools` and output as **Prisms**.
- ❌ Next.js App Router BFF runtime, legacy NextAuth v5 JWE cookie compatibility, or Open Design (`OdProject`/`OdConversation`) migrations.
- ❌ Consumer bloat in Settings (`Wellbeing`, Chrome extension desktop sync, `Voice`, separate `Code` / `Plugins` tabs).
- ❌ Bundling OpenLIT / ClickHouse / Expo Push Service as required runtime infrastructure.

---

## 3. RantAI Engineering Guidelines Compliance & Explicit Deviations

### Automated Gates (`scripts/check.sh`) vs. Process Agreements
- **Mechanically enforced in `scripts/check.sh` & CI:**
  - Format, lint, types, dead code (`cargo machete`, `cargo deny`, `knip`), dependency graph (`cargo metadata` boundary check + Biome import rules), plus CI release supply-chain gates (`cargo audit`, `trivy`, CycloneDX/SPDX SBOM generation, and `cosign` container image signing).
  - File size caps: **1,000 lines** Rust (excluding inline `#[cfg(test)]`), **600 lines** TypeScript. Zero baseline ratchets on greenfield repo.
  - Rust workspace lints (`Cargo.toml`): `unsafe_code = "forbid"`; `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `indexing_slicing`, `allow_attributes_without_reason`, `dbg_macro` = `"deny"`.
  - `clippy.toml` `disallowed-types`: forbids `sqlx::PgPool` outside `agents-db`, and forbids `chrono::NaiveDateTime`.
  - `cargo-deny` `bans.deny`: forbids `bcrypt`, `aes`, `cbc` (legacy NextAuth JWE), and rejects workspace-wide `serde_json/preserve_order` (`cargo tree -e features` check).
  - Grep gates: fails any `#[instrument` missing `skip_all`, fails `_id: String` outside wire DTOs, and fails legacy parity markers (`old route|TypeScript|differences.md|NextAuth|Prisma`) in `backend/`.
  - `.agents/error-codes.tsv` generation (`error_codes.rs` / `error-codes.ts`) + committed OpenAPI spec drift check (`utoipa-axum` → `openapi-typescript`).
  - Dynamic-route tenancy coverage guard (covering dynamic IDs, lists, searches, exports, object downloads, stream resume, and worker jobs under **both** Cookie and Bearer transports).
  - Immutable-merged-migration check (protects already-merged SQL files without blocking new migrations).
  - Fast Rust test hygiene: one `tests/it/main.rs` per crate, `cargo nextest`, `mold`/`lld`, `debug = "line-tables-only"`, per-crate `.sqlx` offline metadata.
- **Process agreements:** Planner writes acceptance/contract tests before worker build; time budget targets `--changed` ≤ 2 min, full ≤ 10 min, CI job ≤ 15 min (hard CI timeout 15m; verified via `cargo build --timings` in M0).

### Wire & Data Conventions (`docs/conventions.md` + *"Where this repository differs"*)
- Native `/v1/<plural-kebab-case>` routes strictly follow `conventions.md`: single `ApiError` body, `X-Request-Id`, `Idempotency-Key` (`idempotency_keys` table; same key + different body → `409 conflict`), paginated `{ "data": [...], "nextCursor": ... }` with `id` tie-break, `is`/`has` booleans, RFC 3339 UTC `*At` (3 decimals), `YYYY-MM-DD` `*On`, `timeoutMs`, no `422`/`402`/`408`.
- **Serde rule:** Structs use `#[serde(rename_all = "camelCase", deny_unknown_fields)]` (never paired with `#[serde(flatten)]`). Enums use `#[serde(rename_all = "snake_case")]` (`rename_all_fields = "camelCase"` for struct variants). Contract tests validate both keys and enum values.
- **Pre-registered error codes:** `insufficient_credits` (`403`, `details.topUpUrl`), `weekly_limit_reached` (`429`, `Retry-After`), `sandbox_unavailable` (`503`), `approval_required` (`409`).
- **Documented Deviations (*"Where this repository differs"*):**
  1. **IDR Money Representation:** `{ "amount": 199000, "currency": "IDR" }` represents **whole rupiah** (matching Midtrans), not ISO 4217 sen. Large internal micro-USD ledger values serialize safely without JS `Number.MAX_SAFE_INTEGER` precision loss.
  2. **Private Prism Preview URLs:** Separate user-content origin receives zero cookies, so private previews use short-lived (≤ 5 min) single-resource HMAC-signed URLs on the content host only.
  3. **External Protocol Routes:** `/v1/chat/completions` follows OpenAI's exact wire/error shape; MCP routes follow MCP spec.

---

## 4. Rust Backend Architecture & Selective Harvest Plan (`backend/`)

### 4.1 Decoupled Vertical-Crate Topology (Zero Rebuild Hubs)

```text
agents-kernel (IDs, ErrorCode, Money, Clock, TenantTx handle)  [rarely changes]
  ├── agents-crypto     (Envelope AES-256-GCM + AAD + KMS/Vault/File KEK)
  ├── agents-egress     (SSRF DNS-pinning HTTP client — no_proxy, redirect guard, net.rs)
  ├── agents-core       (Pure zero-I/O: 5-layer authz, weighted tokens, pinned_params, validation)
  └── agents-db         (Pool, migrations, TenantTx set_config, RLS helpers, SECURITY DEFINER lookups)
        │
        ▼  [Vertical domain crates: own domain + sqlx query! store + axum OpenApiRouter]
  agents-auth · agents-llm · agents-memory · agents-mcp · agents-kb · agents-sandbox · agents-prism
        │
        ▼
  agents-runtime        (Production AI Harness: tool loop, JSON repair, deadlines, compaction,
                         Auto routing, Redis Stream writer, BillingPort trait)
        ├── agents-pipeline  (4-step Agent-native pipelines; reached from runtime via PipelinePort)
        └── agents-billing   (Runtime-selected Cloud BillingPort; On-Premise binds NoopBilling)
        │
        ▼  [Composition roots ONLY import agents-telemetry]
  agents-telemetry      (OTel SDK + OTLP http-proto + GenAI SemConv + allowlist + Incognito suppress)
  agents-server         (Merges OpenApiRouters, serves SPA + /s/{token} OG shell)
  agents-worker         (SKIP LOCKED fair queue + rantai_maintenance jobs)
  agents-eval           (Standalone Eval CLI — never depended on by agents-server)

installer/              (SEPARATE Cargo workspace — Ratatui On-Prem TUI, isolated CI timings)
```

### 4.2 Selective Rust Harvest Matrix (from `RantAI-Agents/rust/` & `agents-cloud/enterprise/`)

Only ~15–20% of the 35.8k source LOC is harvested (pure algorithms, OIDC verification, SSE framing, IP classification, and test oracles). **Zero legacy Prisma SQL, NextAuth JWE, or strangler parity doctrine enters v2.**

| Existing Source | Verdict | Exact v2 Disposition |
|---|---|---|
| `rust/Cargo.toml` | **KEEP** edition 2024, resolver 3, workspace lints. **DROP** `serde_json/preserve_order`, `bcrypt`, `aes`, `cbc`. | Use RFC 8785 (JCS) canonical JSON for hashes; enforce no `preserve_order` via `cargo tree -e features`. |
| `agents-contracts` | **REFACTOR** `error_codes.rs` → `agents-kernel`, `openai.rs` (strip RantAI extensions). **DROP** `ui_stream.rs`, `js_json.rs`. | v2 defines its own versioned OpenAPI SSE union with `{runId}:{seq}` cursors. |
| `agents-core` | **KEEP** `net.rs` (→ `agents-egress`), `validation.rs`, `chat/step_budget.rs`, `tests/boundary.rs`. **REFACTOR** `authz/*` (keep `tests.rs` oracle; switch to `org_unit_closure` + L1–L5 + branded UUIDs), `prompt/*` (fixed prefix order), `tools/{calculator,date_time,json_transform,text_utilities}`, `memory/{text,time,prompt}`. **DROP** `tools/js.rs`, `assistant/{wizard,input,config}.rs`, `memory/{profile,types,fact_keys}.rs`. | Eliminates JS UTF-16 coercion hacks, legacy JSON profile rows, and non-chat wizard flows. |
| `agents-auth` | **KEEP** `oidc/{mod,id_token}.rs` + fixtures (route fetches via `agents-egress`). **REFACTOR** `api_key.rs` (add lookup prefix + checksum), `Principal`. **DROP** `jwe.rs`, `session.rs`, `session_issue.rs`, `mobile.rs` (stateless 30d HS256 JWT), `widget.rs`, `credential.rs`, `base64url.rs`. | Clean v2 session families (`__Host-` cookie + `rsa_`/`rsr_` rotating refresh tokens). |
| `agents-llm` | **KEEP** `sse.rs` (add frame size limit + fuzz), `tests/stub.rs` (PR replay & load tests). **REFACTOR** `client.rs` & `types.rs` (fix 60s total timeout, silent `Client::new()` fallback, missing egress guard, `u64` cached/reasoning usage, blank `{}` tool-arg fabrication). **DROP** static `provider.rs` house map & old `agent_loop.rs`. | Replaced by DB-backed model catalog and production `agents-runtime` harness (§7.4). |
| `agents-store` *(all 18 modules)* | **DROP 100% production code.** **KEEP** `tests/authz_visibility.rs` test design & `seq` ordering lesson only. | Legacy crate uses Prisma quoted `"Assistant"`, `NaiveDateTime`, `String` IDs, `&PgPool`, zero RLS. Rewrite clean vertical stores on `&mut TenantTx` + offline `query!`. |
| `agents-server` | **KEEP** `http/{request_id,client_ip,time}.rs`, `tests/sso_private_networks.rs`. **REFACTOR** `http/{api_error,json}.rs`, `signin/throttle.rs` (move from in-memory to Redis/Postgres ahead of Argon2id). **DROP** `routes/**`, `main.rs`, `config.rs`, `password.rs` (`bcrypt`). | Routes move into vertical crates as `OpenApiRouter`s; old integration tests serve as behavioral specs. |
| `agents-cloud/enterprise/` | **KEEP** Ratatui TUI shell (`main/app/ui`) in **separate workspace `installer/`**. **REFACTOR** to Rust 2024 + workspace lints, drop `--pull always` & Prisma migrate container, make **Redis mandatory**, add `/dev/kvm` + XFS `reflink=1` + `runsc` preflight, 3 DB roles, KEK backup confirmation, and signed air-gapped image bundle (`docker load`). **DROP** SurrealDB, Piston, WhatsApp, `NEXTAUTH_SECRET`. | Product toggles live exclusively in `platform_settings`/`tenant_features`; installer manages infra only. |

---

## 5. Frontend Web SPA & Mobile Expo Readiness (`frontend/`)

### 5.1 Web SPA (`apps/web`)
- **Stack:** **Vite + React 19 + TanStack Router + Bun** (build-time only; static `dist/` served by `agents-server` On-Premise or CDN on Cloud — **zero Node.js/Bun runtime in production**). Public share links (`/s/{token}`) get a 15-line Rust HTML shell with escaped Open Graph `<meta>` tags.
- **Contract Codegen:** `agents-server --emit-openapi` → committed `openapi.json` (CI fails on diff) → `openapi-typescript` + `openapi-fetch` generates `packages/contracts` (declaring both `cookieAuth` and `bearerAuth` + SSE/WS event unions).
- **Strict Import Direction:** `packages/contracts` → `packages/api-client` *(DOM-free tsconfig: injected `fetch`, zero `EventSource`/`document`/cookies)* → `packages/ui` *(web-only: `tokens.json`, pixel icons, Bayer/ASCII skyline)* → `apps/web/features/*` → `apps/web/routes/*`.

### 5.2 Mobile App Readiness (`apps/mobile` — Expo React Native + TS, Built in M6; Backend Hooks in M1)
- **Monorepo Hygiene:** `bunfig.toml` sets `linker = "hoisted"` (Metro compatibility); single pinned React version across Web & Mobile dictated by Expo; share ONLY `packages/contracts`, `packages/api-client`, and `tokens.json` (mobile styling library pinned via spike; `check.sh` runs Biome/tsc/unit only — EAS/prebuild nightly).
- **Dual-Transport Session Families (Built in M1 — Zero Backend Refactor Later):**
  - `user_sessions` models a revocable **session family**: `transport (cookie|bearer)`, `client_kind`, `device_label`, `selected_tenant_id`, `access_hash` (`rsa_` prefix, **15-min TTL**, kept in mobile RAM only), `refresh_hash` (`rsr_` prefix, high-entropy rotating, stored in `expo-secure-store` with `WHEN_UNLOCKED_THIS_DEVICE_ONLY`), `refresh_generation`, `prev_refresh_hash`, `prev_valid_until` (**30-second idempotency grace window** so concurrent 401 refreshes return the same new pair instead of false-positive revoking!), and `family_revoked_at`.
  - Reuse of any token older than `prev_refresh_hash` immediately revokes the entire device family + open streams + writes `audit_events`.
  - **Strict Transport Precedence:** If `Authorization: Bearer` header is present, ignore cookies completely and skip Origin CSRF only on that path. Distinct token prefixes & `SECURITY DEFINER` lookups reject token-type confusion (refresh token on API endpoint → `401`). Never accept tokens in URL query strings. Tenancy guard tests **both** transports.
- **Mobile OAuth PKCE Sign-In:**
  - System browser (`ASWebAuthenticationSession` / Chrome Custom Tabs) hits `/v1/auth/mobile/authorize?code_challenge=S256...&state=...` → server runs standard Web/Tenant-SSO login (DNS-verified domains enforced) → redirects with a **60-second single-use PKCE-bound code** (never a token) → app exchanges `code + verifier` at `/v1/auth/mobile/token`.
  - **Cloud:** Verified **Universal Links / App Links** (`AASA` + `assetlinks.json`).
  - **On-Premise:** Reverse-domain custom scheme with **mandatory PKCE** (RFC 8252 §7.1); tokens keyed strictly by server origin so Server A credentials never reach Server B.
- **Mobile Backgrounding & SSE Resume:**
  - Foreground chat runs stay alive for a **60–120s disconnect grace window** (covered by Redis Stream TTL/MAXLEN) instead of instant cancel on socket drop; explicit **Stop** cancels immediately. On `AppState → active`, mobile resumes via `expo/fetch` with `Last-Event-ID`; trimmed streams return `stream_gap` triggering persisted message refetch.
- **Mobile Prism WebView Isolation:**
  - Dedicated ephemeral, **bridge-free** WebView (`sharedCookiesEnabled=false`, `allowFileAccess=false`, `setSupportMultipleWindows=false`, `mixedContentMode="never"`, `allowsLinkPreview=false`, `onShouldStartLoadWithRequest` restricted strictly to content origin — blocks `rantai://`, `intent://`, `file:`). Zero API auth/cookies attached; signed single-version URL (≤ 5 min, auto-refreshed). Future interactive annotations require native gesture confirmation.
- **Push Notifications (`push_devices`) & App Store Compliance:**
  - `push_devices` FK-linked to `user_session_id` (logout/offboarding/account-switch atomically deactivates tokens; prune on 410/`Unregistered`).
  - Payloads carry **opaque IDs only** (zero chat text, title, or PII; app fetches authorized details on open; **Incognito suppressed before enqueue**).
  - Direct APNs/FCM from Rust on Cloud (no Expo Push Service subprocessor); On-Premise uses optional signed content-free relay or disables push.
  - Hide Midtrans credit top-up purchase UI inside the iOS app (Apple IAP compliance).

---

## 6. Multi-Tenancy, RLS, Database Tuning & Unified Data Model (PostgreSQL 18 + `pgvector` ≥ 0.8)

### 6.1 Airtight PostgreSQL RLS & Tenancy Mechanics
1. **Three DB Roles:** `rantai_migrator` (owns tables/migrations; never used at runtime), `rantai_app` (`NOSUPERUSER NOBYPASSRLS`; granted on **parent tables only**, never directly on partitions), and `rantai_maintenance` (dedicated pool for rollups, partition creation, dead-lease sweeper, deletion purger with narrow table grants).
2. **`TenantTx` (`&mut TenantTx` mandatory on all tenant stores):**
   - Begins transaction with `SELECT set_config('app.tenant_id', $1::text, true), set_config('app.user_id', $2::text, true);`.
   - Single `STABLE` helper `app_tenant_id()` returns `NULLIF(current_setting('app.tenant_id', true), '')::uuid`.
   - Every tenant table enforces `ENABLE + FORCE ROW LEVEL SECURITY`, policies with **both `USING` and `WITH CHECK`**, **composite tenant-qualified FKs** `FOREIGN KEY (tenant_id, ref_id) REFERENCES parent(tenant_id, id)`, and explicit `WHERE tenant_id = $1`. Never hold a `TenantTx` across an LLM stream or HTTP call.
3. **Pre-Tenant Lookups:** Global lookup tables (`session_lookup`, `refresh_lookup`, `api_key_lookup`, `public_link_lookup`, `idp_routes`, `payment_orders`) read ONLY via narrow `SECURITY DEFINER` functions returning `(tenant_id, principal_or_resource_id)`.
4. **Workers:** `jobs` table has no RLS (carries `tenant_id`, `principal_id`); fair per-tenant `SKIP LOCKED` dequeue opens a fresh `TenantTx` per job and re-authorizes before execution.
5. **PgBouncer:** If transaction pooling is used, require PgBouncer ≥ 1.21 (`max_prepared_statements`) or disable `sqlx` statement cache.

### 6.2 Core Tables (All UUID v7 PKs, `created_at`/`updated_at TIMESTAMPTZ`)
- **Identity & Tenancy:** Global `users` (`password_hash` nullable), `tenant_memberships` (`authz_epoch INT`), `user_sessions` (session families, cookie + bearer rotating refresh), `push_devices` (`FK user_session_id`), `user_passkeys`, `identity_providers` (`oidc` M1; `saml` M3+, DNS TXT `verified_domains[]`), `user_identities` (`uq(provider_id, subject)` — zero cross-IdP email auto-linking).
- **Org Hierarchy & 5-Layer RBAC:** `org_units` + **`org_unit_closure`** (maintained in tx), `org_unit_members`, `platform_settings` (L1), `tenant_features` (L2), `org_roles` (L3), `role_assignments` (L4), uniform L5 grants (`agent_grants`, `tool_profile_grants`, `knowledge_grants`, `project_grants`, `prism_grants`, `design_system_grants`, `chat_shares`).
- **Workspace, Chat & Memory:** `projects`, `project_files`, `chat_sessions` (`is_incognito` DB-immutable via trigger; `summary_tsv`/`summary_vec` forced `NULL` when incognito), `chat_messages` (ordered by `seq`), `chat_runs` (`status`, `lease_until`, `checkpoint_tokens`, `last_seq`, `otel_trace_ctx`), `user_personalization`, `memory_entries` (`project_id NULL` vs siloed `project_id`, `source`, `source_message_ids UUID[]`, `valid_from`, `superseded_at`; Delete/Reset hard-deletes content).
- **Agents, Pipelines, MCP & Knowledge (`rantai-kb`):** `agents` (`risk_tier: low|medium|high`, `intended_purpose`, `owner_user_id`, `approved_by`, card embedding in `pgvector` for Auto-routing probe), `agent_api_keys`, `agent_pipelines`, `agent_pipeline_steps`, `agent_pipeline_runs` (approvals bound to `(tenant_id, actor_id, resource_version, tool_schema_sha256, jcs_args_hash)`), `mcp_servers`, `mcp_tools` (`schema_sha256`), `mcp_connections` (envelope-encrypted + `credential_version`), `skills`, `tool_profiles` (`pinned_tool_schema_sha256`, `pinned_params`), and `knowledge_base_refs` (tenant-scoped metadata + `knowledge_grants` delegating heavy document ingestion, chunking, hybrid search, and citations directly to **`rantai-kb`** behind `KnowledgePort` — zero duplicate `knowledge_chunks` table in `agents-db`).
- **Compliance & AI Governance:** `consent_records` (append-only proofs of Privacy/DPA acceptance, training opt-in, delegated MCP consent), `ai_incidents` (user-reported unsafe/wrong output queue + resolution trail), `tenant_retention_policies` (`retention_days`, `legal_hold`), and `model_catalog` metadata (provider, data-retention/zero-training terms, residency).
- **Prisms & Design Systems:** `design_systems`, `prisms`, `prism_versions` (immutable S3 manifest; CubeCoW snapshot is local cache only), `prism_comments`, `prism_public_links` (**256-bit random token hash**, never UUID v7).
- **Immutable Accounting & Multi-Bucket Billing:** `model_pricing_rates` & `fx_rates` (append-only triggers), `usage_events` (monthly `RANGE(occurred_at)` partitions 3 months ahead, **NO default partition**, opaque UUIDs only — **ZERO PII**, no FK cascades), `usage_daily_rollups`, `org_budget_alerts`, `credit_grants` (`included | pooled | topup`, `expires_at`), `credit_reservations` (`idempotency_key` unique, `reserved | dispatched | settled | unknown_reconciling | released`), `credit_ledger_entries`, `payment_orders` + `payment_events` (`uq(order_id, status)`), `subscriptions`, `invoices`, `idempotency_keys`, `audit_events` (append-only triggers, opaque UUIDs only — zero PII).

### 6.3 PostgreSQL 18 SOTA Runtime Settings & Vector Boundary
- **Target Engine:** **PostgreSQL 18** (native `uuidv7()`, async I/O `io_uring`, B-tree skip scans, `transaction_timeout`, data checksums ON by default; backward-compatible with managed PG 16/17 on On-Premise since Rust generates UUID v7).
- **Why `pgvector` in `agents-db` (Instead of Qdrant) + `rantai-kb` for Heavy Knowledge:**
  - Heavy multi-tenant document RAG lives exclusively in **`rantai-kb`** behind `KnowledgePort`.
  - `pgvector 0.8` inside `agents-db` is used **only** for lightweight, ACID-coupled vectors (`conversation_search` chat summaries and Auto-Agent routing probes). Keeping them inside Postgres guarantees atomic RLS, zero dual-write drift on Incognito/Delete/UU PDP erasure, and zero extra stateful vector DB to cluster/backup on Cloud or On-Premise.
  - Production `pgvector 0.8` guardrails: `halfvec` (float16, ~50–60% smaller HNSW index) + `SET LOCAL hnsw.iterative_scan = 'relaxed_order'` + **`hnsw.max_scan_tuples = 20000`** + hybrid FTS (`tsvector('simple', ...)` + `pg_trgm`) combined via RRF.
- **Role-Level Timeout Guardrails:**
  - `rantai_app`: `statement_timeout = '15s'`, `lock_timeout = '3s'`, `idle_in_transaction_session_timeout = '10s'`, `transaction_timeout = '30s'`.
  - `rantai_migrator`: `lock_timeout = '2s'` + mandatory `CREATE INDEX CONCURRENTLY` / expand-contract for zero-downtime migrations.
- **Indexing, High-Churn Autovacuum & Observability:**
  - Every tenant B-tree index leads with **`(tenant_id, ...)`** (plus keyset tie-break `id DESC` and partial predicates `WHERE superseded_at IS NULL` / `WHERE deleted_at IS NULL`).
  - High-churn tables (`jobs`, `chat_runs`, `credit_reservations`, `user_sessions`) set `autovacuum_vacuum_scale_factor = 0.02`, `autovacuum_analyze_scale_factor = 0.01`, and `fillfactor = 80` (for HOT updates).
  - Enable `pg_stat_statements` + `auto_explain` (`log_min_duration_statement = 500ms`, `auto_explain.log_parameter_max_length = 0` for zero PII in DB logs); route heavy `/admin` exports & analytics to Read Replica when available.

---

## 7. Hardened Subsystem Contracts

### 7.1 Security, RBAC, Egress & Delegated MCP
- **SSO & Abuse Protection:** DNS TXT domain verification for tenant SSO; `__Host-` session cookies + `Origin` CSRF check; rate limiting per IP/key/tenant ahead of Argon2id (`spawn_blocking` + semaphore); SCIM / offboarding bumps `authz_epoch` and revokes active streams, push tokens, and delegated MCP profiles.
- **Execution-Time Re-Auth:** Every retrieval, SSE replay, queued job, and approved pipeline step re-runs `authz::authorize` via `org_unit_closure` immediately before execution. No view → `404`; view without edit → `403`.
- **`agents-egress` & `agents-crypto`:** DNS-pinning HTTP client (`.no_proxy()`, `redirect::Policy::none()`, blocking RFC1918/loopback/link-local/metadata/IPv4-mapped IPv6/ULA/NAT64 across MCP, OIDC/JWKS, SAML, webhooks, scraper, git clone); AES-256-GCM envelope encryption with AAD `(tenant_id, table, row_id, column, key_version)` + KMS/Vault/File KEK rotation.
- **Delegated MCP (`shared_individual`):** Pinned `schema_sha256` + `additionalProperties: false` (`tools/list_changed` auto-disables delegation until re-approved); server-side `pinned_params`; OAuth refresh serialized in Postgres `SELECT ... FOR UPDATE` + `credential_version` fencing.

### 7.2 Memory, Personalization & Incognito
- **Strict 3-Level Separation:** User General (`project_id IS NULL`) vs. Siloed Project (`project_id = P`) vs. Chat/Incognito.
- **Anti-Poisoning & Anti-Exfiltration:** Extractor reads **only `role=user` turns** (never RAG, MCP tool results, or Prism HTML), runs with zero tools, rejects instruction/URL/email patterns, never auto-modifies `manual` entries, shows undoable notice, injects memory as quoted data. Web CSP restricts `img-src 'self' <proxy>` and markdown strips/proxies external images. Incognito is DB-immutable, never indexed, and purges on server TTL.

### 7.3 Prisms, Content Origin & CubeSandbox
- **Separate Content Origin:** One separate domain on Cloud (`rantaiusercontent.com`) or one extra hostname + cert on On-Premise (`uc.<company>`) — **no per-Prism wildcard subdomains**. Serves `CSP: sandbox allow-scripts` (never `allow-same-origin`); parent verifies `event.source === iframe.contentWindow` + `MessageChannel` + nonce + parent user gesture before *"Send to agent"*.
- **CubeSandbox & Fallback:** M0 go/no-go spike for `/dev/kvm`, XFS `reflink=1`, VMGenID entropy reseed, `CubeEgress` deny-all; **`gVisor (runsc)` fallback** for non-KVM/VMware hosts. Layout Guard hard-fails on JS errors & overflow after `document.fonts.ready`; **Decks** use structured slide model → HTML preview & `pptxgenjs` + LibreOffice round-trip check.

### 7.4 Production AI Harness (`agents-runtime`), OTel GenAI (`agents-telemetry`) & Eval CLI (`agents-eval`)
- **`agents-runtime` Harness Primitives (Closing Every Gap Audited in Legacy `agent_loop.rs` & `client.rs`):**
  1. **Per-tool timeout + cancellation propagation:** `tokio::select!` racing tool call vs cancel & `timeoutMs`, propagating MCP `notifications/cancelled` and sandbox kill; durable tool-call ID (`{run_id}:{step}:{idx}`) for downstream idempotency.
  2. **4-part HTTP deadlines:** `connect_timeout` + 120s first-token deadline + inter-chunk idle timeout + overall run deadline (replaces old 60s total timeout).
  3. **Tool-call JSON repair & schema validation:** Bounded frame/arg byte caps, repair fences/trailing commas, reject blank `{}` fabrication, validate against pinned schema, return synthetic tool error (max 1–2 retries) instead of aborting the turn.
  4. **Doom-spiral detection & graceful step exit:** Halt on repeated `(tool, JCS(args))` or repeated identical error; final `tool_choice: none` step on step-budget hit; bounded parallel execution for read-only tools (serial for side-effecting tools); tool output truncation + binary detection.
  5. **Prompt caching & safe compaction:** Fixed prefix order with tools sorted alphabetically; compaction preserves `tool_call`/`tool_result` pairs, never compacts system/memory blocks, and never feeds compaction summaries into Memory; Incognito disables cache reuse.
  6. **Accurate usage & retries:** `u64` input/cache_read/cache_write/output/reasoning + `source: provider|estimated` (never silent zero on cancel/missing counts); retries only before first token; per-(provider, model) circuit breaker.
  7. **Detached durable execution:** Redis Stream (`XADD run:{id} MAXLEN`, event ID `{runId}:{seq}`, 15s heartbeat, `X-Accel-Buffering: no`, 10m SIGTERM drain, 60–120s disconnect grace window); tool results checkpointed to Postgres; pod crash → lease expiry → `failed / unavailable` (never silently re-runs side effects).
- **OTel-Native GenAI Observability (`agents-telemetry` — Zero OpenLIT Hard Dependency):**
  - Pinned `opentelemetry` / `opentelemetry_sdk` / `opentelemetry-otlp` (`http-proto`, no `grpc-tonic`) / `tracing-opentelemetry` isolated in `agents-telemetry` (composition roots only; domain crates depend ONLY on `tracing`).
  - **Nonblocking failure isolation:** `BatchSpanProcessor` with bounded drop-on-full queue + drop counter + ≤ 2s `force_flush` on SIGTERM (zero readiness dependency; CI tests black-hole TCP collector & refused collector).
  - **Strict Privacy & Cardinality Gates:** `check.sh` enforces `#[instrument(skip_all)]`; attribute **allowlist** processor; `error.type = ErrorCode` (never `%e` / raw provider error); templated `http.route` only; drop inbound `baggage` & untrusted public `traceparent`; **Incognito** suppresses all session/message/conversation IDs & disables content capture permanently; **CI canary leak test** verifies prompts/tool args/errors never appear in spans, events, logs, or metric labels.
  - **Metrics cardinality strictly bounded:** ONLY `{gen_ai.operation.name, provider_family, catalog_model_or_other, error_type, edition, plan_tier}` — NEVER `tenant_id`, `user_id`, `run_id`, `agent_id`, or free-text BYOK model IDs (opaque UUIDs on traces only).
  - **Zero vendor lock-in:** Pinned GenAI SemConv constants in `agents-telemetry::genai` + `schema_url` + detached-run **span links** (across HTTP/approval boundaries) + example OTel Collector `transform` configs for **OpenLIT**, **Langfuse**, and **Grafana Tempo** (each advertised only after a real rendering test).
- **Standalone Eval CLI (`agents-eval` — Never Depended on by `agents-server`):**
  - **PR Replay Mode:** Deterministic `tests/stub.rs` fixtures through real `agents-runtime` ($0 cost; gates cancellation, approvals, replay, schema repair, bounded spend).
  - **Nightly Live Mode:** Budget-capped, synthetic versioned JSONL datasets, deterministic graders + pinned LLM judge, Wilson intervals on 60-prompt Prism suite, 100-turn Auto-routing, and RAG citation recall@k (never on SeaLion runner).

### 7.5 Cloud Subscriptions, Multi-Bucket Metering & DR
- **Locked Cloud Ladder (On-Premise BYOK):** Free (`Nano`, Rp 0) → Lite (`Nano+Swift`, 1.5k Frontier, **Full solo features**, Rp 79k) → Pro (`Nano+Swift+Prime`, 4k Frontier, **Full solo features** + 3× headroom, Rp 199k) → Team (`+Team collab`, 6k pooled/seat, Rp 299k/seat) → Max (20k Frontier, Rp 899k) + Top-Up PAYG (`Rp 30/credit`, never expires).
- **Atomic Per-Attempt Holds:** Two short transactions (`reserve` in `included → pooled → topup` order → `dispatched` → `settled`), tied to `chat_runs.lease_until`; Midtrans SHA-512 + status-API reconciliation + refund clawback + VA/QRIS manual renewal/dunning; Redis Lua weekly weighted house-token limiter with equal-cost fallback or `429 weekly_limit_reached` (never silent expensive fallback); committed PPN/FX margin worksheet + `fx_rates`.
- **Erasure & DR:** `requested → grace (30d) → purging → purged` + post-restore deletion replay; `pgBackRest` PITR + S3 versioning + separate KEK backup (**RPO ≤ 15m, RTO ≤ 1h**).

### 7.6 High Availability, 4-Process Isolation & Cell-Based Multi-Cluster Topology
- **4 Isolated Runtime Process Boundaries (Modular Monolith — Not 13 Microservices):**
  1. **`agents-server`** *(Stateless API & Streaming, 2+ Multi-AZ replicas)* — Zero sticky sessions, zero local disk state; SSE clients resume across pods via Redis Streams (`Last-Event-ID`).
  2. **`agents-worker`** *(Stateless Async Jobs, 2+ Multi-AZ replicas)* — Isolates heavy PDF/KB indexing, Memory extraction, Scheduled Pipelines, rollups, and erasure so background spikes or OOMs never impact live chat.
  3. **`CubeSandbox` / `gVisor` Pool** *(Isolated Untrusted Compute)* — Dedicated sandbox nodes with strict CPU/RAM/timeout quotas; host-local `CubeCoW` snapshots are pure cache rebuildable from S3 `prism_versions`.
  4. **`content-origin`** *(Stateless Static/Edge Proxy + CDN)* — Serves Prism previews and public shares directly from S3 with zero app cookies and zero load on `agents-server`/Postgres.
- **Data Tier HA:** PostgreSQL 18 Primary + Multi-AZ Standby (CloudNativePG / Patroni / Managed RDS) + PgBouncer ≥ 1.21, Redis Sentinel/Cluster Multi-AZ, S3/MinIO Multi-AZ durability.
- **Cell-Based Multi-Cluster & Data Residency (Zero Active-Active DB Split-Brain):**
  - Each region or dedicated enterprise deployment runs as an **autonomous Cell** (e.g., `cell-jkt` for Indonesia UU PDP data residency, `cell-sg` for SEA, `cell-dedicated-<enterprise>`), housing its own 4 runtime tiers + Postgres/Redis/S3.
  - Every tenant is homed to one Cell (`tenant.home_cell_id`), keeping blast radius strictly per-cell and compliance residency airtight.
  - **Day-1 Cell-Portability Invariants:** (1) zero local disk state on API/Worker, (2) globally unique **UUID v7** primary keys everywhere (never DB sequences), (3) strict `tenant_id` scoping on every table + S3 object keys prefixed by `{tenant_id}/...` so migrating a tenant from a shared cluster to a dedicated enterprise cluster requires zero schema rewrite.

### 7.7 ISO Compliance Readiness (Technical Controls Built In)
Aligned to the latest active international standards (note: organizational certification also requires company ISMS/PIMS/AIMS policies & audits outside code):
- **ISO/IEC 27001:2022 (+ Amd 1:2024) — Information Security (ISMS):**
  - Supply-chain & vulnerability management (A.8.8): CycloneDX/SPDX SBOM emitted per build, `cosign`-signed container images & air-gapped bundles, `cargo audit` + `trivy` CI gates.
  - Data masking & privileged access (A.8.11, A.8.2): optional pre-egress PII redaction guardrail for enterprise tenants calling external LLMs; time-boxed, approval-gated, fully audited break-glass support access.
  - Core controls already locked: 5-layer RBAC, `FORCE` RLS, envelope AES-256-GCM + AAD, SSO/SCIM, immutable `audit_events`, SSRF `agents-egress`, PITR DR drills.
- **ISO/IEC 27701:2025 (Standalone Second Edition) — Privacy (PIMS · UU PDP & GDPR):**
  - Configurable per-tenant retention (`tenant_retention_policies`) with automated purge jobs + **`legal_hold`** override.
  - Auditable **`consent_records`** ledger recording policy/DPA version, actor, scope, and timestamp.
  - Core controls already locked: Data export, Incognito immutability, tenant erasure + post-restore deletion replay, zero-PII opaque UUID ledgers, sensitive-topic memory OFF by default, Cell data residency (`cell-jkt`).
- **ISO/IEC 42001:2023 — AI Management System (AIMS):**
  - AI Asset & Risk Inventory (A.4 / A.5): `agents` carry `risk_tier` (`low | medium | high`), `intended_purpose`, `owner_user_id`, and `approved_by`; `model_catalog` stores Model Card metadata (provider, residency, zero-retention/DPA terms) exportable from `/admin`.
  - Transparency & Provenance (A.8.2): explicit AI attribution (`Answered by [Agent]`, source page citations, model/version provenance on Prism exports).
  - Incident Reporting & Oversight (A.8.4, A.9): user-facing *"Report unsafe / wrong output"* flows into `/admin`'s **`ai_incidents`** queue with audit trail, complementing Pipeline Approval Gates, MCP `Ask first` floors, and `agents-eval` regression gates.

---

## 8. Milestones (M0 → M6) & Execution Orchestration Plan

### 8.1 Agent Orchestration & Model Routing (Locked)
To keep velocity high without burning premium quota or risking silent regressions:

| Role | Provider & Model | Scope & Guardrails |
|---|---|---|
| **Lead Architect / Planner / Scaffolder / Reviewer** | `antigravity / gemini-4-neon` (`thought_level: high`) | Owns M0 scaffolding, OpenAPI/type contracts, SQL migrations, **planner-written acceptance, tenancy & concurrency tests** (locked in `.agents/protected-paths`), PR diff review, and merge integration. |
| **Primary Worker Pool** | `opencode / opencode-go/hy4-flash-free` (`variant: high`) | Default parallel workers for bounded Rust & TypeScript micro-slices inside isolated git worktrees. Empirically benchmarked **`39/39`** on RantAI Guidelines (`T1` 21/21 · 145s, `T3` 5/5 · 105s, `T4` 13/13 · 139s; `0` scope/lint violations). |
| **Secondary / Escalation Worker** | `opencode / opencode-go/deepseek-v4-pro` (`variant: high`) | Paid OpenCode Go secondary worker for parallel overflow, trickier backend/algorithm slices, and immediate escalation if `hy4-flash-free` hits the **2-attempt kill switch** on a slice. *(No `deepseek-v4.1-flash`, no `hungerg-free`, no public stealth `-alpha-free` routes.)* |
| **UI Craft & Risky-Path Independent Reviewer** | `claudeAgent / claude-opus-5-5` (`effort: medium` UI / `high` fresh security review) | Owns high-craft Web UI screens (`apps/web`, `packages/ui`, design system) and fresh-context independent audits on `.agents/risky-paths` (`agents-auth`, `agents-db` RLS, `agents-egress`, `agents-crypto`, `agents-billing`, `agents-sandbox`). |

**Mechanical Worker Safety Loop (per slice):**
1. Lead writes the slice spec, target file scope, and failing acceptance/contract test first (locked in `.agents/protected-paths`).
2. Worker runs in `isolation: "worktree"` and must pass `scripts/check.sh` + `guard-diff.sh --scope` before handoff.
3. Max **2 attempts** on `hy4-flash-free`; on 2nd failure, escalate cleanly to `opencode-go/deepseek-v4-pro` (never loosen gates or skip tests).
4. Lead reviews diff + handoff; any touch to `.agents/risky-paths` gets a fresh independent `claude-opus-5-5` review before merge.

### 8.2 Milestone Roadmap (M0 → M6)

| Milestone | Scope | Exit Gates |
|---|---|---|
| **M0 — Foundation, Harvest & Sandbox Spike** | Bootstrap (`guidelines/install.sh new`), 13-crate Rust skeleton + selective leaf harvest (`net.rs`, `validation.rs`, `oidc`, `sse.rs`, `stub.rs`, `http/*`), `cargo build --timings` proof, `agents-db` (`set_config` + `app_tenant_id()` + `FORCE` RLS + `SECURITY DEFINER` lookups), `agents-crypto`, `agents-egress`, `agents-telemetry`, Vite SPA + `tokens.json` + OpenAPI codegen (DOM-free `api-client`), **CubeSandbox KVM/XFS spike (+ gVisor fallback)** | `scripts/check.sh` green (<2m changed / <10m full); single-conn two-tenant RLS test; SSRF + black-hole OTel + canary leak tests; anti-debt harvest grep/deny gates; spike signed off |
| **M1 — Identity, OIDC, Dual-Transport Auth, 5-Layer RBAC & Content Origin** | `agents-auth` (Argon2id semaphore, `__Host-` cookie + `rsa_`/`rsr_` rotating refresh family + 30s grace window, `/v1/auth/mobile/*` PKCE, OIDC + DNS TXT domains, Origin CSRF), `org_unit_closure` + 5-layer `authz`, `/v1/me/capabilities`, `audit_events`, separate content-origin site, Admin Console | SQL vs `authorize` property test + independent allow/deny matrix; 10-parallel refresh `JoinSet` test; cross-tenant OIDC takeover test; tenancy guard passing on both Cookie & Bearer |
| **M2 — Chat, AI Harness, Durable Streams, Projects, Memory, Incognito & Usage Ledger** | `agents-llm` (fixed timeouts/usage/egress), `agents-runtime` (full harness + Redis Stream replay + 60–120s disconnect grace + `BillingPort` `NoopBilling` writing `usage_events`), Projects, `agents-memory` (3-level + user-only extractor + image proxy CSP), immutable Incognito, Claude-style Sidebar + 8-tab Settings modal, `agents-eval` PR replay mode | Pod-kill + reconnect stream replay; PR replay eval suite; Project↔General cross-leak & prompt-injection poisoning tests; Incognito zero-read/write/telemetry canary proof |
| **M3 — Agents, Hardened MCP, Pipelines, KB & Enterprise Auth** | `agents-mcp` (`shared_individual` schema-hash pinning + Postgres `FOR UPDATE` refresh + approval gates), `skills`, `agents-pipeline` (execution-time re-auth), `agents-kb` (`rantai-kb` / `pgvector` 0.8), Auto-agent routing, `/v1/chat/completions` + WS, SAML 2.0 + Passkeys + SCIM 2.0 | Concurrent OAuth refresh + crash-after-rotation; `tools/list_changed` & `pinned_params` bypass test; revocation-before-execution pipeline test; SAML signature-wrapping corpus |
| **M4 — Prisms, Design Systems, CubeSandbox & Live Evals** | `agents-sandbox` (CubeSandbox / gVisor + VMGenID reseed + Layout Guard + structured Deck→`pptxgenjs` + pooled LibreOffice), `agents-prism` (7 kinds, versions, `data-rid` patching, `MessageChannel` comments, Claude Design studio + `design-rules.md`), signed private previews & 256-bit public links, **nightly live `agents-eval` (60-prompt Prism + routing + RAG)** | Browser origin-isolation & `postMessage` spoofing gate; comment→*"Send to agent"* patch regression; 60-prompt eval baseline with Wilson intervals |
| **M5 — Cloud Billing, On-Prem Installer & Launch DR** | `agents-billing` (`credit_grants`, per-attempt lease holds, Midtrans webhook + status API, refunds/dunning, Redis Lua weekly limiter, `fx_rates`, margin worksheet, Admin Forecast), tenant erasure state machine, **`installer/` (`enterprise/` refactored: Rust 2024, mandatory Redis, KVM/XFS preflight, signed offline tarball)**, PITR restore & KEK rotation drills | Parallel `JoinSet` spend/settle/sweeper race tests; duplicate Midtrans across month boundary; PITR restore + deletion replay drill; air-gapped offline install rehearsal |
| **M6 — Mobile App (`apps/mobile`)** | Expo React Native + TS app sharing `packages/contracts`, `packages/api-client`, `tokens.json`; Universal Links / On-Prem PKCE fallback, SecureStore refresh rotation, `expo/fetch` SSE resume, bridge-free Prism WebView, direct APNs/FCM opaque push (`push_devices`) | Signed-device cold-start callback, background suspension resume, account-switch push isolation, and WebView navigation-block tests |

---

## 9. Two-Round Cross-Audit Resolution Ledger

| Round & Area | Raised By | Key Flaws Caught & Locked Fixes |
|---|---|---|
| **R1 · RLS, SSO Takeover, Multi-Bucket Credits, SSE Replay, Opaque Origin, Memory Poisoning, Erasure, Vite SPA** | Opus High & Codex Astra | Fixed `set_config` + `NULLIF`, composite FKs, `SECURITY DEFINER` pre-tenant lookups, DNS-verified SSO, `credit_grants` buckets + per-attempt leases, Redis Streams replay, single separate content host + `__Host-` + `MessageChannel`, user-only memory extractor + CSP image proxy, opaque-ID ledgers + erasure state machine, and Vite SPA over Next.js. |
| **R2 · Selective Rust Harvest** | Opus High & Codex Astra | Dropped all 18 Prisma-coupled `agents-store` modules, all `agents-server/routes/**`, `ui_stream.rs`, `js_json.rs`, `tools/js.rs`, `bcrypt`, NextAuth JWE, and `serde_json/preserve_order`; isolated `installer/` into its own Cargo workspace; fixed `client.rs` 60s total timeout, `u64` cached/reasoning usage, blank `{}` tool args, and `enterprise` `--pull always` + mandatory Redis. |
| **R2 · Mobile Expo & Dual-Transport** | Opus High & Codex Astra | Upgraded single Bearer to `rsa_`/`rsr_` rotating refresh family with 30s concurrent-refresh grace window; resolved §6.3 disconnect conflict via 60–120s grace window; Universal Links (Cloud) + PKCE custom scheme (On-Prem); bridge-free ephemeral Prism WebView; opaque-ID direct APNs/FCM push bound to `user_session_id`; `bunfig.toml` hoisted + DOM-free `api-client` gate; hide Midtrans IAP on iOS. |
| **R2 · AI Harness & OTel GenAI** | Opus High & Codex Astra | Added per-tool timeout/cancel propagation, 4-part HTTP deadlines, tool JSON repair, doom-spiral detection, safe compaction, sorted tool prefix caching; isolated OTel SDK in `agents-telemetry` (`http-proto`, bounded drop-on-full batch queue, black-hole collector test); `#[instrument(skip_all)]` + allowlist + canary leak test; strict low-cardinality metric labels; split PR deterministic replay vs nightly live `agents-eval`. |
