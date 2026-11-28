# RantAI Cloud — Models, Subscriptions & Usage Metering Plan

Date: 2026-11-28  
Companion to: `docs/design/platform-architecture-plan.md`, `docs/design/settings-architecture.md`, `docs/design/prism-quality-research.md`

---

## 1. Core Strategy: Dual-Rail Model Routing (High Margin + Generous UX)

- **On-Premise / Enterprise:** Strictly **BYOK** / self-hosted OpenAI-compatible endpoints (`vLLM`, `Ollama`, `LiteLLM`, Azure OpenAI, Bedrock Gateway, or customer OpenRouter key) with `BILLING_ENABLED=false` (Admin Console still tracks token usage & cost forecast).
- **RantAI Cloud (SaaS):** Runs on **two cleanly separated rails** so everyday usage feels abundant while guaranteeing **61–63% worst-case gross margin** and **~80% real blended gross margin**:
  1. **Rail 1 — `RantAI` House Models (`Included`):** White-labeled models (`RantAI Nano`, `RantAI Swift`, `RantAI Prime`) served via direct low-cost committed/token-plan upstream (e.g., MiniMax Token Plan, swappable anytime server-side without breaking user Agents). Metered by **weekly weighted token allowance** — **never deducts Frontier Credits**.
  2. **Rail 2 — `Frontier` Models & Compute (`Credits`):** 100+ frontier models via OpenRouter (`Claude`, `GPT`, `Gemini`, `DeepSeek`, etc.) plus embeddings & heavy sandbox runs. Metered in **Credits** (`1 credit = $0.001` upstream cost ≈ `Rp 15.7` @ `Rp 15,700/USD`).

---

## 2. Cloud Subscription Ladder (Locked Feature & Model Cut)

| Tier | Price / mo | RantAI Models *(Included, weekly reset)* | Frontier Credits *(OpenRouter, monthly reset)* | Feature Access | Worst-Case Margin *(100% burn)* | Blended Margin *(~40% burn)* |
|---|---|---|---|---|---|---|
| **Free** | **Rp 0** | `Nano` only *(small daily cap)* | `0` | Chat + basic Prism preview, 1 Agent, 1 Project | — *(acquisition)* | — |
| **Lite** | **Rp 79.000** | `Nano` + **`Swift`** *(5M weighted tokens/wk)* | **1.500** *(max modal Rp 23,5k)* | **Full solo features** *(excl. Team)*: Projects, Memory, Prisms + CubeSandbox exports (`.pptx`/`.docx`/`.xlsx`), Design Systems, Personal Tools/MCP, Scheduled Pipelines | **~61%** | **~79%** (~Rp 62k/user) |
| **Pro** | **Rp 199.000** | `Nano` + `Swift` + **`Prime`** *(15M weighted tokens/wk)* | **4.000** *(max modal Rp 62,8k)* | **Full solo features** *(excl. Team)* + **`RantAI Prime`** (1M context, vision, flagship reasoning) + 3× limits & storage | **~63%** | **~82%** (~Rp 163k/user) |
| **Team** *(per seat)* | **Rp 299.000** | `Nano` + `Swift` + `Prime` *(25M weighted tokens/wk)* | **6.000 / seat** *(pooled org, max Rp 94,2k)* | Everything in Pro + **Team collaboration**: Shared Prisms (RBAC + Comments), Shared Tool Profiles (`shared_individual`), Org Knowledge, 5-layer RBAC (`chat_only`), Admin Cost Forecast & Audit Log | **~63%** | **~82%** (~Rp 245k/seat) |
| **Max** | **Rp 899.000** | `Nano` + `Swift` + `Prime` *(60M weighted tokens/wk)* | **20.000** *(max modal Rp 314k)* | Full solo + agency power headroom + priority CubeSandbox | **~61%** | **~80%** (~Rp 720k/user) |
| **Top-Up PAYG** | **Rp 30 / credit** *(min 1k = Rp 30k)* | — | **Never expires** *(modal Rp 15,7 + fee)* | Auto-reload optional; spent automatically only after monthly included credits reach 0 | **~46%** | **~46%** |

### Why This Upgrade Path Converts Cleanly
- **Free → Lite (Rp 79k):** Unlocks the **entire solo product** (`RantAI Swift`, Memory, Design Systems, CubeSandbox exports, Scheduled Pipelines, Personal MCP Tools, + 1.5k Frontier Credits) without frustrating solo users with paywalls on core workflows.
- **Lite → Pro (Rp 199k):** Unlocks **`RantAI Prime`** (1M context + vision + flagship reasoning) and **~3× weekly & credit headroom**.
- **Pro → Team (Rp 299k/seat):** Triggered naturally the moment a second teammate needs **Shared Prisms (RBAC + Comments)**, **Shared Tool Profiles**, **Org Knowledge**, pooled credits, and **Admin Governance**.

---

## 3. Metering, Caching & Anti-Loss Guardrails

1. **Weighted Weekly Token Metering for `RantAI` House Models (Replaces Raw Message Count):**
   - Prevents a single 200k-context Prism or 5-step Pipeline turn from consuming 50× a normal chat while counting as "1 message".
   - Weight formula:
     ```text
     weighted_tokens = (input_tokens + 3 * output_tokens) * model_weight
     # model_weight: rantai/nano = 0.5, rantai/swift = 1.0, rantai/prime = 3.0
     ```
   - Platform-wide protection remains intact (`RANTAI_MONTHLY_TOKEN_BUDGET` cached in Redis) + per-org weekly reset (Monday `00:00 UTC`).
   - UI never exposes scary million-token numbers — shows clean `% used · Resets Monday` + pace warning (matching Claude's Usage tab).
2. **Automatic Prompt Caching (Silent +15–25% Margin Lift):**
   - Enable upstream prompt caching across OpenRouter, Anthropic, MiniMax, and DeepSeek for static prefixes (system instructions, `<user_memory>` / `<project_memory>`, Design System `design-rules.md`, Knowledge context).
3. **Included Credits vs. PAYG Top-Up Rules:**
   - Monthly subscription Frontier Credits **reset each billing cycle** (no rollover; natural 35–45% average utilization funds servers, Postgres, and CubeSandbox).
   - Purchased **PAYG Top-Up Credits never expire** and support optional `Auto-reload` capped by the user's `Monthly spend limit`.
4. **Provider Circuit-Breaker Fallback:**
   - Primary for `rantai/*` → direct MiniMax API (Token Plan).
   - On upstream `429` / `5xx` or global token budget saturation → graceful automatic fallback to an equivalent low-cost OpenRouter route (configurable via env) so active chats and scheduled pipelines never hard-fail.

---

## 4. User-Facing UX (`Model Picker` & `Settings → Usage`)

- **Composer Model Picker (2 Clean Groups):**
  - `Auto` *(routes everyday turns to `RantAI Swift` and complex tasks to `RantAI Prime` — keeps user Frontier Credits lasting 5× longer)*
  - **RantAI** *(badge: `Included`)*: `RantAI Nano`, `RantAI Swift`, `RantAI Prime` *(locked badge on Lite for `Prime`)*
  - **Frontier** *(badge: `Credits`)*: `Claude`, `GPT`, `Gemini`, `DeepSeek`, etc. via OpenRouter
- **`Settings → Usage` (2 Clear Bars):**
  1. **RantAI Models (Included):** Weekly `% used`, reset day/time, pace heads-up, caption *"Does not deduct Frontier credits"*.
  2. **Frontier & Compute Credits:** Monthly `used / total credits`, PAYG balance (*"Never expires"*), and Monthly spend cap.
  3. **This week's usage by feature:** `Chats`, `Prisms & Sandbox`, `Agents & Pipelines`, `Knowledge & Citations`.
