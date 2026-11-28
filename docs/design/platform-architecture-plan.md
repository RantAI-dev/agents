# RantAI Agents — Scalable Platform Plan: MCP Tool Profiles, RBAC, Admin Console & Usage/Cost Analytics

Status: Draft for owner review (2026-11-27).
Scope: Unified architecture for **RantAI Agents OSS (On-Premise)** and **RantAI Cloud** — one core codebase, zero fork.
Builds on: `docs/design/identity-and-access.md` (5-layer RBAC, `OrgUnit`, SSO, `AuditLog`) and `docs/design/unified-workspace.md` (projects, shared memory, chat-first workflows & media).

---

## 1. Design Principles (Lessons from RantAI-Lakehouse & agents-cloud)

We audited `RantAI-Lakehouse` and `agents-cloud` before designing this plan.

| Pattern | Source | Verdict for RantAI Agents |
|---|---|---|
| DB-enforced append-only `audit_event` (`BEFORE UPDATE/DELETE/TRUNCATE` triggers) | Lakehouse `0142` | **Adopt** — never rely on app convention alone. |
| Append-only versioned pricing rates (`effective_from`, never mutate old rates) | Lakehouse `0148` | **Adopt & upgrade** — store exact `provider_cost_micro_usd` + `billed_micro_usd` snapshot at ingest too. |
| Dedicated Admin Console (`users`, `roles`, `sso`, `sessions`, `service-identities`, `audit`, `usage`) | Lakehouse `src/app/(admin)` | **Adopt** — keep Workspace UI clean and jargon-free; move governance to `/admin`. |
| Flat comma-separated `role.permissions` text column | Lakehouse | **Replace** — use normalized `org_roles` + `permissions TEXT[]` + nested `OrgUnit` from `identity-and-access.md`. |
| Unpartitioned `UsageRecord` queried live on every chat turn | `agents-cloud` | **Replace** — monthly Postgres range partitions on `usage_events` + incremental `usage_daily_rollups`. |
| No dual-valuation (actual provider USD cost vs billed credits/chargeback) | Both | **Add** — essential to predict AI bills, track Cloud gross margin, and run On-Premise department chargeback. |

---

## 2. MCP, Tool Profiles & Skills Architecture

### 2.1 Core Tables

```text
mcp_servers              Registered server definitions (native_mcp today; composio adapter later)
  ├── mcp_tools          Discovered tool catalog + org-level hard safety floor (e.g. mandatory ask_first)
  ├── mcp_connections    Encrypted auth tokens/secrets (per-user OAuth, org shared key, or delegated owner OAuth)
  └── tool_profiles      Curated, shareable capability bundles created by Tool/MCP Creators or auto-created per agent
        ├── tool_profile_skills  (M:N) Operational SKILL.md docs explaining how to use this profile safely
        ├── tool_profile_grants  (RBAC) subject_type (org|unit|user) -> level (use|manage)
        └── agent_tool_profiles  (M:N) Agents consuming the profile

skills                   Independent, versioned Markdown playbooks (reusable across tool_profiles AND agents)
```

### 2.2 Three MCP Auth & Sharing Modes

| Mode | Real-World Examples | Credential Resolution | Security Controls |
|---|---|---|---|
| **`individual`** | Gmail, Google Drive, personal Jira | Uses `mcp_connections` where `user_id = acting_user`. Prompts inline OAuth in chat if unconnected. | Strict per-user isolation; users never see each other's data. |
| **`shared`** | Finance ERP, internal DB MCP, DocuSign org key | Uses 1 org-scoped `mcp_connections` row (`user_id IS NULL`). | Managed by Admin / Tool Creator; encrypted at rest with tenant DEK/KMS. |
| **`shared_individual`** *(delegated OAuth)* | Head of Legal shares their Google Drive SOP folder or Notion workspace with 50 staff | Uses `tool_profiles.delegated_connection_id` (creator's OAuth) for callers granted access to that `tool_profile`. | **Mandatory safeguards:** (1) explicit tool whitelist, (2) server-side `pinned_params` (e.g. locked `folder_id` / `database_id` LLM cannot override), (3) explicit owner consent + 1-click revoke, (4) Admin org kill-switch (`allow_delegated_mcp`), (5) auto-revoke if owner leaves org, (6) dual-identity `AuditLog` (`acting_user_id` + `credential_owner_id`). |

### 2.3 Local-First → Composio Path (Zero Schema Rewrite)
- **Phase 1 (Local / On-Premise):** `provider = 'native_mcp'` with Universal MCP Client (Streamable HTTP + Legacy SSE + OAuth 2.1 DCR RFC 7591 + Bearer/Custom Headers). Works 100% air-gapped.
- **Phase 2 (Cloud Managed Apps):** Add `provider = 'composio'` adapter behind `mcp_servers` & `mcp_connections` for Google Drive/Gmail/Slack without CASA delay. `tool_profiles`, `skills`, `grants`, and `agents` stay untouched.
- **Google Drive Low-Friction Option:** Support `drive.file` + Google Picker for native RantAI branding with zero CASA Tier 2 audit.

### 2.4 Agent-Native Pipelines & Media-as-Tool (4-Item Focused Workspace)
To keep positioning sharp and avoid maintaining bloated standalone n8n or Midjourney clones, the workspace `BUILD` surface centers strictly on **4 pillars: `Agents` · `Prisms` · `Tools` · `Knowledge`**:
- **Agent-Native Pipelines (`agent_pipelines` / `agent_pipeline_steps` inside an Agent):**
  - Instead of a separate drag-and-drop node canvas, any Agent can optionally enable a **Pipeline** tab with **4 structured step primitives**:
    1. `Trigger` — Chat invocation, Schedule (Cron), Webhook, or File upload.
    2. `Agent Step` — Runs this Agent (or hands off to another granted Agent) with deterministic step order and optional structured output.
    3. `Branch` — Plain-language condition routing (no JS/JSONPath expressions).
    4. `Approval Gate` — Pauses execution until a designated reviewer/team approves or rejects.
  - Because Pipelines live inside `Agent`, there is **one RBAC grant model (`assistant_grants`)**, one API surface, and automatic per-step cost attribution in `usage_events`.
- **Media Generation as Built-in Tool + Prism:**
  - `generate_image`, `generate_video`, and `generate_audio` live inside the `Tools` registry (gated by RBAC `media.image` / `media.video` and metered in `usage_events`), and outputs live as **Prisms** inside Chats and Project Files — no isolated `Media library` silo.

### 2.5 Prisms (Living, Versioned Agent Outputs — Replacing "Artifacts")
RantAI's living deliverable system is named **Prism** (plural: **Prisms**), covering Pages, Decks, Docs, Sheets, Diagrams, Motion, Images, and 3D inside one unified model (merging chat outputs and Studio mode from `artifacts-research.md`):
- **Editing model (Agent-first):** Every Prism edit creates an immutable version (`v1 → v2 → v3`) executed **by the Agent** (via chat or targeted element comments → *"Send to agent"*). Direct manual user editing is intentionally deferred to structured formats only (Docs & Sheets) in a later phase.
- **Element-anchored comments:** Anchors (`data-rid`, CSS selector, text quote, element screenshot, slide index, or video frame) are computed **inside** the sandboxed preview and sent via `postMessage`.
- **Prism RBAC (`prism_grants`):** Uses the same `(subject_type: org|unit|user, subject_id)` inheritance with 3 clear access levels:
  1. **`view` (`Can view`)** — Inspect live Prism & version history.
  2. **`comment` (`Can comment`)** — View + pin element comments, reply, and @mention teammates.
  3. **`collaborate` (`Can collaborate`)** — Comment + trigger Agent edits (*"Send to agent"*), creating new versions. (`manage` for owner/admin adds sharing & publishing.)
- **Isolated sandbox & snapshot links:** Public share links serve immutable snapshots (or "follow latest") from an isolated user-content origin (`<prismId>.usercontent.<domain>`, `CSP: sandbox`, never `allow-same-origin`), gated by Org Admin's `sharing.external` feature flag.
- **User-Created Design Systems (`design_systems` + `design_system_grants`):** Users/teams can create reusable Brand Kits (via website URL import, brand PDF/logo upload, W3C `tokens.json`, or chat) and share them via RBAC (`org | unit | user`). Selected Design System tokens are injected directly into **Tencent CubeSandbox** (`RustVMM + KVM`, XFS `CubeCoW` snapshots, E2B-compatible API) alongside a curated 15-component UI kit and deterministic Chromium DOM Layout Guard — delivering 9/10 Prism quality regardless of which LLM the user selects. Details in `docs/design/prism-quality-research.md`.

---

## 3. Scalable 5-Layer RBAC & Dedicated Admin Console

### 3.1 Authorization Model
Extends `identity-and-access.md` §3.2 & §3.8 with one pure decision path (`agents-core::authz::authorize`) plus **PostgreSQL Row-Level Security (RLS)** on tenant-scoped tables as defense-in-depth:

1. **Layer 1 — Deployment (`platform_settings` / env):** Cloud vs On-Premise capability flags (`billing.enabled`, `composio.enabled`, `media.video`, `mcp.delegated_allowed`).
2. **Layer 2 — Organization (`org_features` + Cloud plan caps):** Org-level on/off switches, capped by active plan in Cloud or licence in On-Premise.
3. **Layer 3 — Roles (`org_roles`):** Built-in (`owner`, `admin`, `tool_creator`, `agent_builder`, `member`, `chat_only`) + custom org-defined roles with granular feature & action permission slugs (`chat.use`, `projects.use`, `agents.create`, `agents.manage`, `tools.read`, `tools.mcp.register`, `tools.profile.create`, `tools.profile.share_delegated`, `knowledge.manage`, `workflows.create`, `workflows.use`, `media.image`, `media.video`, `analytics.usage.read`, `analytics.cost.read`, `audit.read`, `org.members.manage`, `org.sso.manage`).
4. **Layer 4 — Assignments (`role_assignments`):** Bound to `org | unit (nested department/team) | user` — directly editable or synced from IdP groups (Keycloak, Entra ID, Google, SAML 2.0).
5. **Layer 5 — Uniform Resource Grants:** Every buildable capability uses the exact same `(subject_type: org|unit|user, subject_id, level: use|manage)` grant pattern with downward unit inheritance:
   - **`assistant_grants`** — which users/teams/departments may chat with (or edit) a specific Agent.
   - **`tool_profile_grants`** — which users/teams/departments (and their agents) may use a specific MCP Tool Profile.
   - **`knowledge_grants`** — which users/teams/departments may attach or query a Knowledge Base.
   - **`project_grants` & `chat_shares`** — shared project folders and read-only chat links.

### 3.1b First-Class "Chat-Only Member" Mode (Enterprise & Gov Standard)
A company or government deployment can assign staff the **`chat_only`** role (or disable `agents.create`, `tools.*`, `knowledge.*`, `workflows.*`, `media.*` at Org or Role level):
- **Sidebar auto-collapses to pure Chat:** Driven by `GET /api/me/capabilities`, the entire `BUILD` section (`Agents`, `Tools`, `Knowledge`, `Workflows`, `Media library`) disappears completely — zero dead links, zero confusion.
- **Scoped Agent Picker:** In `New chat`, the user only sees and can invoke Agents explicitly granted to them directly, through their Team/Department (`OrgUnit`), or to the whole `Org`. (If only 1 agent is granted, it is pre-selected automatically.)
- **Scoped MCP Execution:** Even inside an allowed Agent, any `individual` or `tool_profile`-gated MCP tool still passes `authz::authorize` + `tool_profile_grants` on every server-side tool call — UI hiding is convenience; backend SQL + RLS + `authz` is the hard security boundary.

### 3.2 Workspace vs Admin Console Separation

- **Workspace (`/`)** — Everyday surface for all users:
  - Clean, jargon-free `Home`, `Projects`, `Agents`, `Tools` (view available apps/profiles, connect personal accounts, revoke own delegated connections), `Knowledge`, `Workflows`, `Media`.
  - Navigation items and action buttons are driven by `GET /api/me/capabilities`.
  - Footer shows an **`Admin`** entry point **only** if the caller holds at least one admin/governance permission.
- **Admin Console (`/admin`)** — Dedicated governance surface (identical core in Cloud Enterprise & On-Premise):
  1. **Overview & Usage Analytics** — Token usage, actual AI spend vs budget/credits, 30-day burn-rate forecast, breakdown by Department/Team, User, Agent, Model, and MCP provider (Native vs Composio).
  2. **People & Teams** — Users, nested Departments/Teams (`OrgUnit`), invites, active sessions revocation, IdP sync status.
  3. **Roles & Feature Access** — Built-in & Custom Roles permission matrix, Org feature toggles, and **"Check access"** debugger (explains *why* a user is allowed/denied).
  4. **Tools & MCP Governance** — Register Company MCP servers, curate org `Tool Profiles`, attach default `SKILL.md`, enforce hard approval floors (`Ask first`), toggle `allow_member_custom_mcp` and `allow_delegated_mcp`, import OpenAPI.
  5. **SSO & Security** — OIDC (Keycloak, Entra ID, Google), SAML 2.0, domain discovery, JIT provisioning, IdP group → Team/Role mapping, API keys / service identities.
  6. **Audit Log** — Immutable, filterable, CSV/JSON-exportable trail of all RBAC changes, SSO edits, MCP connections, delegated tool calls, and external approval decisions.
  7. **Billing & Plan (Cloud) / Models & Infra (On-Premise)** — Swappable module controlled by Layer 1 Deployment config.

---

## 4. Auditable Usage, Cost Attribution & Bill Forecasting Ledger

### 4.1 Core Data Model (PostgreSQL 16 Native — No Extra Infra Needed for On-Premise!)

1. **`model_pricing_rates` (Append-Only, inspired by Lakehouse `0148`):**
   - `id, provider, model_id, currency ('USD'), input_micro_per_1m BIGINT, cached_input_micro_per_1m BIGINT, output_micro_per_1m BIGINT, reasoning_micro_per_1m BIGINT, flat_micro_per_call BIGINT, credit_multiplier NUMERIC(10,4), effective_from TIMESTAMPTZ, created_by, created_at`
   - Guarded by `BEFORE UPDATE/DELETE/TRUNCATE` triggers.
   - In Cloud: populated by RantAI ops for house models + OpenRouter sync. In On-Premise: admin enters either API contract prices OR self-hosted GPU amortized token rates for internal chargeback.

2. **`usage_events` (Immutable Monthly Range-Partitioned Ledger):**
   ```sql
   CREATE TABLE usage_events (
     event_id                UUID NOT NULL DEFAULT gen_random_uuid(),
     occurred_at             TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
     organization_id         TEXT NOT NULL,
     unit_id                 TEXT,          -- user's primary department/team snapshot at event time
     user_id                 TEXT NOT NULL,
     credential_owner_id     TEXT,          -- set when shared_individual MCP was used
     resource_type           TEXT NOT NULL, -- chat | mcp_tool | workflow | media | embedding
     assistant_id            TEXT,
     session_id              TEXT,
     provider                TEXT NOT NULL, -- openrouter | anthropic | vllm | native_mcp | composio
     model_id                TEXT,
     mcp_server_id           TEXT,
     tool_profile_id         TEXT,
     tool_name               TEXT,
     tokens_input            INT NOT NULL DEFAULT 0,
     tokens_cached_input     INT NOT NULL DEFAULT 0,
     tokens_output           INT NOT NULL DEFAULT 0,
     tokens_reasoning        INT NOT NULL DEFAULT 0,
     latency_ms              INT,
     status                  TEXT NOT NULL, -- ok | error | blocked | approval_denied
     pricing_rate_id         UUID,
     provider_cost_micro_usd BIGINT NOT NULL DEFAULT 0, -- actual infra/API cost to operator
     billed_credits          INT NOT NULL DEFAULT 0,    -- credits deducted (Cloud) or internal units
     billed_micro_usd        BIGINT NOT NULL DEFAULT 0, -- billable / chargeback amount
     idempotency_key         TEXT NOT NULL,
     PRIMARY KEY (event_id, occurred_at)
   ) PARTITION BY RANGE (occurred_at);
   ```
   - **Integer arithmetic (`BIGINT` micro-USD, `$1 = 1,000,000`)** eliminates floating-point rounding drift.
   - **Append-only triggers** prevent tampering; historical partitions archive via `DETACH PARTITION CONCURRENTLY` → Parquet on S3/MinIO (zero `DELETE` vacuum bloat).
   - **Snapshot `unit_id` & `provider_cost_micro_usd` at ingest** so department moves or future price changes never corrupt historical invoices or reports.

3. **`usage_daily_rollups` (Pre-Aggregated Fast Analytics Table):**
   - Keyed by `(day, organization_id, unit_id, user_id, assistant_id, provider, model_id, resource_type)`.
   - Updated asynchronously via worker / lightweight upsert batch every minute (or atomic flush at turn end).
   - Powers all Admin dashboards, CSV exports, and budget alerts in **<10ms** without scanning raw `usage_events`.

4. **`org_budget_alerts` (Predict & Guard AI Spend — Cloud & On-Premise):**
   - `organization_id, unit_id?, monthly_budget_micro_usd, warn_thresholds INT[] (e.g. [50, 80, 100]), hard_cap BOOLEAN, notify_channels JSONB`.
   - **Forecasting formula (deterministic, zero ML bloat):**
     - `month_to_date_spend` + (`7_day_weighted_daily_burn` × `remaining_days_in_month`)
     - Surfaces projected month-end AI bill, confidence band (min/max daily rate), top cost drivers (Model / Agent / Team / User), and Cloud **Gross Margin** (`plan_revenue - provider_cost`).

5. **`audit_events` (Append-Only Compliance Trail):**
   - Extends `identity-and-access.md` §3.7 with Lakehouse's `0142` DB-enforced immutability triggers.
   - Records `actor_user_id`, `credential_owner_id?`, `organization_id`, `action`, `target_type`, `target_id`, `decision (allowed|denied)`, `reason`, `ip_address`, `metadata JSONB`, `occurred_at`.

---

## 5. Phased Implementation Roadmap

1. **Phase 1 — Local & On-Premise Core (No External SaaS Dependency):**
   - Schema migrations for `mcp_servers`, `mcp_connections`, `skills`, `tool_profiles`, `tool_profile_skills`, `tool_profile_grants`, `agent_tool_profiles`.
   - Universal Native MCP Client (Streamable HTTP, OAuth 2.1 DCR, Bearer/Headers) + `shared_individual` `pinned_params` enforcement + approval gates.
   - DB-enforced append-only `audit_events` & partitioned `usage_events` + `model_pricing_rates` + `usage_daily_rollups`.
2. **Phase 2 — Dedicated Admin Console (`/admin`) & 5-Layer RBAC:**
   - Ship `/admin` console: Usage & Cost Forecast, People & Teams (`OrgUnit`), Roles & Feature Access (+ *"Check access"*), Tools & MCP Governance, SSO, and Audit Log.
   - Clean up Workspace `/tools` so it is strictly end-user facing, driven by `/api/me/capabilities`.
3. **Phase 3 — Cloud Extensions & Composio Adapter:**
   - Wire `provider = 'composio'` adapter into `mcp_servers` + cost-per-call tracking inside `usage_events` (so we see exact Composio vs Native MCP spend and know when to migrate high-volume apps to native OAuth).
   - Wire Cloud `Billing & Plan` tab + platform-wide multi-tenant gross margin dashboard for RantAI operators.
