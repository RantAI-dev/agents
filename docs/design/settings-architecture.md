# Workspace Settings Architecture (Claude-Calibrated, RantAI-Scoped)

Date: 2026-11-28  
Companion to: `docs/design/memory-and-personalization.md`, `docs/design/prism-quality-research.md`, `docs/design/platform-architecture-plan.md`

---

## 1. UX Pattern & Navigation Model

Settings opens as a **centered overlay modal (`980px × 760px`, max `92vw × 88vh`)** directly over the current chat or workspace view so users can adjust preferences, memory, or billing and press `Esc` / `×` without losing their place.

- **Left Rail (`228px`):**
  - Live **Search** filter (`Search settings…`) that filters matching sections across tabs.
  - **Group 1 — Account & Plan:** `Account`, `Billing` *(Cloud only)*, `Usage`
  - **Group 2 — Workspace & AI:** `Appearance`, `Personalization`, `Capabilities`, `Notifications`, `Privacy`
  - **Pinned Footer:** `API keys ↗` (opens developer keys view; hidden if disabled by Admin RBAC)
- **Right Pane:** Calm, single-column scrollable sections with generous spacing, hairline dividers, terse copy, and zero engineering jargon.

---

## 2. Keep vs. Cut Audit (Against Claude Settings)

We intentionally adopt Claude's calm hierarchy and high-utility controls while **cutting consumer bloat and product-specific clutter** that do not belong in RantAI Cloud / On-Premise:

| Claude Section / Control | Decision | Rationale for RantAI |
|---|---|---|
| **Account** (Photo, Name, Call name, Work role, Org ID, Active sessions, Passkey, Delete account) | **Keep** | Core identity, session revocation, and passkey security needed by both Cloud & On-Premise users. |
| Chrome sign-ins, Trusted devices, Local devices, Chrome extension toggle | **Cut** | Desktop/Chrome-extension specific; irrelevant to web Cloud & On-Premise. |
| **Billing** (Plan, Payment method, Usage credits + Auto-reload, Tax ID, Invoices PDF, Cancel) | **Keep (Cloud only)** | Essential for RantAI Cloud SaaS. Hidden completely in On-Premise installs. |
| Anthropic API org credit link, Fable reset | **Cut** | Claude-specific promo/product plumbing. |
| **Usage** (Credit meter, Pace heads-up, Spend limit cap, Breakdown by product) | **Keep (Adapted)** | Adapted to RantAI's real pillars: `Chat`, `Prisms`, `Agents & Pipelines`, `Knowledge`. |
| **Appearance** (Theme, Interface font, Transcript width, Motion, Contrast, Code theme & font) | **Keep + RantAI Backdrop** | Adds RantAI's **Home backdrop (`Dither` / `ASCII` / `Off`)**. Cuts *Dynamic conversations virtualization* & *Anthropic Serif*. |
| **Your Claude → Personalization** (Instructions + Memory toggles + Sensitive topics OFF by default + Manage General/Project memories + Import/Export/Pause/Reset) | **Keep (1:1 parity)** | Exact 3-level Claude Memory & Personalization architecture (`memory-and-personalization.md`). |
| **Capabilities** (Prisms, Charts in chat, Sandbox file creation + Sandbox internet allowlist, Design systems, Tools readiness & suggestions) | **Keep (Adapted)** | Maps directly to **Prisms**, **CubeSandbox**, **Design Systems**, and **MCP Tools**. Cuts *Voice (Buttery)* & *Claude in Chrome*. |
| **Notifications** (Finished responses, Scheduled tasks/pipelines, Prism @mentions, Prism comments, Prisms shared with you) | **Keep (Adapted)** | Essential for async Agent pipelines and collaborative Prism commenting/sharing. Cuts *Code sessions* & *Dispatch*. |
| **Privacy** (Data protection summary, Model improvement opt-in, Export data, Shared chats, Shared Prisms, Uploaded files, Memory preferences) | **Keep (Adapted)** | Clean enterprise transparency; `Help improve models` is hard-OFF on Enterprise & On-Premise. Cuts *Location metadata* & *Code sessions*. |
| **Wellbeing** (Break reminders, Quiet hours, Reflect) | **Cut** | Consumer wellness bloat; out of place in an enterprise/pro AI workspace. |
| **Plugins** & **Code** tabs | **Cut** | RantAI already has **Tools** (MCP + Skills) as a first-class sidebar destination. |

---

## 3. Cloud vs. On-Premise & Admin Policy Overrides

- **Cloud Edition:** Shows all 8 tabs (`Billing` active with Stripe/Tax ID/Invoices/Auto-reload).
- **On-Premise Edition:** Automatically hides `Billing`, locks `Help improve models` to OFF (*"On-Premise workspace — your data never leaves your network"*), and surfaces an Admin-configured `CubeSandbox Egress` read-only policy under `Capabilities → Use internet in sandbox`.
- **Enterprise Admin Overrides:** Any toggle governed by Workspace Admin (e.g., *Memory disabled for Legal*, *Sandbox internet blocked*, *Delete account disabled under SSO/SCIM*) renders as disabled with a single calm caption (`Managed by workspace admin`) — never silently ignored.
