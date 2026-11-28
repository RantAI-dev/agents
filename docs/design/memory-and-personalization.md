# Memory, Personalization, Incognito Mode & Workspace Sidebar (SOTA Spec)

Date: 2026-11-27  
Companion to: `docs/design/platform-architecture-plan.md` & `docs/design/prism-quality-research.md`

---

## 1. Design Goal: Exact Claude Parity + SOTA Retrieval & Enterprise Isolation

Users expect an AI workspace to remember how they work without ever feeling creepy, leaking client context across projects, or locking them into an opaque black box. RantAI adopts **Claude's transparent 3-level Memory & Personalization model** — enhanced with Mem0-style real-time CRUD extraction and lightweight temporal superseding — while enforcing strict multi-tenant and RBAC boundaries for both Cloud and On-Premise deployments.

### Why This Architecture Beats Alternatives (2025–2026 SOTA Benchmark)

| Approach | Strength | Weakness | What RantAI Adopts |
|---|---|---|---|
| **Claude Memory & Personalization** | Human-readable categorized entries, full user CRUD/Pause/Reset/Import/Export, strict Project silos, on-demand `conversation_search` & `recent_chats`, hard Incognito boundary | Closed ecosystem | **Core UX & 3-level isolation architecture (1:1 parity)** |
| **Mem0** | Fast asynchronous `ADD / UPDATE / DELETE / NOOP` extraction with conflict resolution | Flat vector facts harder for users to audit cleanly | **Real-time incremental extraction & deduplication pipeline** |
| **Zep (Graphiti)** | Bi-temporal validity (`valid_from` / `invalid_at`) prevents stale facts from resurfacing | Heavy temporal knowledge-graph ops & latency overhead | **Lightweight `valid_from` / `superseded_at` columns in Postgres (zero extra graph DB)** |
| **Letta (MemGPT)** | Explicit self-editing memory blocks | Extra tool-call latency on simple turns | **Compact synthesized memory block (<800 tokens) + on-demand recall tools** |

---

## 2. The Three Strictly Separated Memory Levels

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│ LEVEL 1: USER / GENERAL LEVEL  (Applies to General Chats only)               │
│  • Personalization (Explicit Profile Preferences, Role, Tone, Rules)         │
│  • General Memory Bank (Auto-extracted, categorized, user-editable entries)  │
│  • On-Demand Tools: conversation_search() & recent_chats() [project_id=NULL] │
├──────────────────────────────────────────────────────────────────────────────┤
│ LEVEL 2: PROJECT LEVEL  (Strictly Siloed per Project)                        │
│  • Project Instructions + Project Knowledge Files (RAG)                      │
│  • Project Memory Bank (Isolated auto-extracted entries for THIS project)    │
│  • On-Demand Tools: conversation_search() & recent_chats() [project_id=P]    │
│  • HARD RULE: Zero cross-leak between Project A, Project B, & General Chats  │
├──────────────────────────────────────────────────────────────────────────────┤
│ LEVEL 3: CHAT LEVEL & INCOGNITO MODE                                         │
│  • Working Context + Automatic Long-Chat Compaction (keeps active decisions, │
│    Prism versions, and open questions intact across 100+ turn threads)       │
│  • Incognito Mode (Top-right Ghost Toggle):                                  │
│      - Zero memory read (no User/Project memory injected)                    │
│      - Zero memory write (extractor disabled)                                │
│      - Not saved to Recents / excluded from conversation_search & training   │
│      - Runs outside Projects (Project picker disabled while Incognito is ON) │
└──────────────────────────────────────────────────────────────────────────────┘
```

### 2.1 Level 1 — User-Level Memory & Personalization

1. **Personalization (Explicit Profile Preferences):**
   - Free-form *"What should RantAI know about you?"* field (role, stack, preferred output format, language/conciseness) + optional tone preset (`Balanced`, `Concise`, `Formal`, `Technical`).
   - Always user-authored; never silently overwritten by the model.
2. **Categorized General Memory Bank:**
   - Synthesized automatically in the background from **non-project, non-incognito** chats.
   - Organized into transparent, human-readable categories:
     - **Work & Role** *(e.g. "Leads product engineering at Acme; deploys both Cloud SaaS and air-gapped On-Premise.")*
     - **Preferences & Style** *(e.g. "Prefers calm, terse UI copy without internal engineering jargon; favors concise bullet points.")*
     - **Active Context** *(e.g. "Currently preparing Q3 pricing launch and evaluating CubeSandbox for Prisms.")*
   - **Sensitive-Attribute Guardrail (Excluded by Default):** The extractor prompt and classifier explicitly drop health/medical conditions, political beliefs, religion, personal relationship details, credentials/API keys, and financial PII unless the user explicitly enters them in Profile Preferences.
3. **Full User Control (`Settings → Personalization & Memory`):**
   - **Toggle `Generate memory from chats`** (on/off).
   - **Toggle `Search past chats`** (enables/disables `conversation_search` & `recent_chats` tools).
   - **Inline Edit & Delete** on every single memory entry (plus instant *"Forget that"* chat command).
   - **Pause Memory:** Freezes new memory extraction while continuing to apply existing saved entries.
   - **Import & Export:** One-click **Import** (paste exported memory from ChatGPT, Claude, or Markdown — parsed into clean categorized entries for user confirmation) and **Export** (download as `.md` or `.json`).
   - **Reset Memory:** Hard-deletes all general memory entries (with confirmation modal).

### 2.2 Level 2 — Project-Level Memory (Strict Context Silo)

- Every Project (`Q3 launch`, `Legal Audit`, `Thesis research`) maintains its own **Project Memory Bank** (`project_memory_entries`), completely isolated from General Memory and from other Projects.
- **Why strict isolation matters:** A consultant working in *Client A* and *Client B* Projects — or an employee with a *Board Deck* Project and casual general chats — must never have facts, terminology, or attachments bleed across boundaries.
- **Inside a Project chat, context assembly pulls ONLY:**
  1. Explicit User Profile Preferences (communication style/tone only — optional per-project override).
  2. `Project Instructions` + `Project Knowledge Files` (RAG).
  3. `Project Memory` (synthesized from chats inside this Project).
  4. `conversation_search` / `recent_chats` strictly filtered to `WHERE project_id = :current_project_id`.
- Users can view, edit, delete, pause, or reset each Project's memory individually from either the Project sidebar or the **Project memories** tab in `Settings → Personalization & Memory`.

### 2.3 Level 3 — Chat-Level Context & Incognito Mode

1. **Working Context & Compaction:**
   - Within an active chat, recent turns remain verbatim. When conversation history exceeds 75% of the active model's effective context window, an automatic compaction pass summarizes older turns into a structured `<conversation_checkpoint>` preserving decisions, cited document IDs, active Prism version IDs, and unresolved questions.
2. **Incognito Mode (Top-Right Ghost Toggle):**
   - Placed in the **top-right corner** of New Chat (`home.html`) and Chat views (`citations.html`) as a crisp ghost icon toggle button.
   - When enabled on a new chat:
     - Top bar / composer subtly shifts to an unmistakably calm Incognito state with a concise badge: **`Incognito · Not saved to history or memory`**.
     - Project selector is disabled (`Incognito chats stay outside projects`).
     - Server sets `is_incognito = true`:
       - **No Memory Read:** Neither General Memory nor Project Memory is injected into the system prompt.
       - **No Memory Write:** Post-turn memory extraction job is never enqueued.
       - **No History Persistence:** Excluded from sidebar `Recents`, `conversation_search`, and `recent_chats`. Ephemeral session state is discarded on close/expiry (or purged per org compliance retention TTL, max 30 days for enterprise abuse logging if enabled by Admin).
       - **No Model Training / Eval Logging:** Hard-excluded from telemetry/training pipelines.

---

## 3. On-Demand Past-Chat Recall Tools

Following Claude's architecture, RantAI does **not** inject raw past transcripts into every prompt. Instead, the agent receives two lightweight, strictly scoped tools when `Search past chats` is enabled (and `is_incognito = false`):

```ts
// Tool 1: Hybrid keyword + semantic search over past chats within the active scope
conversation_search({
  query: string,         // natural language or keywords
  max_results?: number,  // default 5, max 10
  after?: string,        // ISO date
  before?: string,       // ISO date
})

// Tool 2: Chronological retrieval for temporal queries ("what did we discuss yesterday?")
recent_chats({
  n?: number,            // default 5, max 15
  sort_order?: "desc" | "asc",
  before?: string,
  after?: string,
})
```

- **Implementation:** Runs directly on **PostgreSQL** (`tsvector` full-text index + `pgvector` HNSW on compact turn-pair summaries) — zero external search cluster needed for Cloud or On-Premise.
- **Mandatory SQL Scope Predicate (Enforced in Repository, Never Prompt):**
  ```sql
  WHERE tenant_id = $1
    AND user_id = $2
    AND is_incognito = FALSE
    AND deleted_at IS NULL
    AND (
      ($3::uuid IS NULL AND project_id IS NULL)
      OR project_id = $3::uuid
    )
  ```
  This single predicate guarantees tenant isolation, user isolation, Incognito invisibility, and Project silo enforcement at the database layer.

---

## 4. Real-Time Memory Extraction Pipeline (Model-Agnostic)

Memory extraction runs **asynchronously after assistant turn completion** (zero impact on chat streaming latency) and works cleanly across any user-configured model:

1. **Eligibility Gate:** Skip immediately if `is_incognito = true`, `memory_enabled = false`, `memory_paused = true`, or org admin disabled memory.
2. **Candidate Extraction:** Fast background pass compares the latest user+assistant exchange against the current scoped memory list (≤ 40 active entries) and outputs structured JSON actions:
   - `ADD { category, content }` — durable fact, preference, or ongoing project decision.
   - `UPDATE { id, content }` — refines or replaces an outdated entry (sets `superseded_at = now()` on the previous row and creates a new row with `valid_from = now()` for full audit/undo).
   - `DELETE { id }` — user explicitly retracted or said *"forget X"*.
   - `NOOP` — ephemeral Q&A, one-off lookup, or sensitive/PII content.
3. **Token Budget & Synthesis Cap:** Active entries injected into `<user_memory>` or `<project_memory>` are strictly capped at **≤ 800 tokens** (ordered by recency + reinforcement count), keeping prompt overhead minimal and preventing context rot.

---

## 5. PostgreSQL Data Model

```sql
-- 1. Explicit user profile & memory settings
CREATE TABLE user_personalization (
  tenant_id           UUID NOT NULL,
  user_id             UUID NOT NULL,
  profile_instructions TEXT NOT NULL DEFAULT '',
  tone_preset         TEXT NOT NULL DEFAULT 'balanced',
  memory_enabled      BOOLEAN NOT NULL DEFAULT TRUE,
  memory_paused       BOOLEAN NOT NULL DEFAULT FALSE,
  chat_search_enabled BOOLEAN NOT NULL DEFAULT TRUE,
  updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, user_id)
);

-- 2. Categorized memory entries (scope='user' when project_id IS NULL, scope='project' otherwise)
CREATE TABLE memory_entries (
  id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  tenant_id           UUID NOT NULL,
  user_id             UUID NOT NULL,
  project_id          UUID NULL,          -- NULL = General User Memory; non-NULL = Project Memory
  category            TEXT NOT NULL,      -- 'work' | 'preferences' | 'context' | 'project_facts' | 'project_decisions'
  content             TEXT NOT NULL,
  source              TEXT NOT NULL,      -- 'auto' | 'manual' | 'imported'
  source_chat_id      UUID NULL,
  valid_from          TIMESTAMPTZ NOT NULL DEFAULT now(),
  superseded_at       TIMESTAMPTZ NULL,   -- soft history when updated
  superseded_by       UUID NULL,
  created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_memory_active ON memory_entries (tenant_id, user_id, project_id)
  WHERE superseded_at IS NULL;

-- 3. Chat session privacy flag & search index
ALTER TABLE chat_sessions
  ADD COLUMN is_incognito BOOLEAN NOT NULL DEFAULT FALSE,
  ADD COLUMN summary_text TEXT,
  ADD COLUMN summary_tsv  TSVECTOR GENERATED ALWAYS AS (to_tsvector('simple', coalesce(title,'') || ' ' || coalesce(summary_text,''))) STORED,
  ADD COLUMN summary_vec  VECTOR(1536);

CREATE INDEX idx_chat_search_scope ON chat_sessions (tenant_id, user_id, project_id, updated_at DESC)
  WHERE is_incognito = FALSE AND deleted_at IS NULL;
```

### Enterprise & Admin Governance (Cloud + On-Premise)
- Workspace Admins can configure organization-wide policy in `Admin Console → Security & Memory`:
  - Allow / disable User Memory and Project Memory per org or role.
  - Allow / enforce Incognito Mode defaults for sensitive departments (e.g. Legal / M&A).
  - Configure Incognito retention (`Immediate zero-retention` default for On-Premise, or configurable compliance window).
  - All `Reset`, `Export`, and policy changes write an append-only row to `audit_events`.

---

## 6. Workspace Sidebar Redesign (Claude Proportions in RantAI Style)

Based on direct visual ergonomics review, the sidebar replaces cramped `13px` boxed icons and noisy uppercase section headers with **Claude's calm, high-legibility layout** rendered strictly in RantAI's tokens (`tokens.json`, Geist, sky-blue accent):

1. **Top Row:** Collapse sidebar button (`18px` icon) on the left + RantAI mascot mark & `RantAI` wordmark (clean, zero clutter).
2. **Primary CTA:** Full-width soft rounded **`+ New chat`** button (`38px` tall, clean flat surface — no heavy blue ring).
3. **Flat Primary Navigation Stack (`19px` crisp unboxed icons, `14px` labels, `38px` row height — RantAI's own menu items):**
   1. `Search`
   2. `Projects`
   3. `Agents`
   4. `Prisms` *(Design Systems live as a tab inside Prisms, not as a separate sidebar entry)*
   5. `Tools` *(hidden if admin disables workspace tools for role)*
   6. `Knowledge` *(hidden for `chat_only` RBAC members)*
4. **Recents Section:** Collapsible **`Recents ▾`** label with a clean filter icon on the right → spacious flat list of recent chat titles (`13.5px`, no repeated chat bubble icon on every row, subtle hover background).
5. **Clean Footer User Pill + Claude-Style Popover Menu:**
   - Removes the cramped Credits box from the sidebar footer completely.
   - Footer shows a single clean pill: **`[SF] Shiro · Pro ▾`** (plus quick Settings/Console icon on right if desired, matching Claude's airy footer).
   - Clicking opens a floating **User Popover Menu**:
     - Email header (`shiro@acme.co`)
     - `Settings` *(opens Profile / Personalization & Memory)*
     - `Usage` *(credits, token usage & plan limits)*
     - `Admin console` *(shown only to admins)*
     - `Language`
     - `Get help`
     - Divider
     - `View all plans` *(Cloud)*
     - `API keys`
     - Divider
     - `Log out`
