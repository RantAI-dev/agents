# Prism Generation Quality Research: Closing the Gap with Claude, v0, Lovable, Gamma & Manus

Date: 2026-11-27
Context: Follow-up to `docs/design/artifacts-research.md`, establishing why RantAI's current artifact outputs lag behind market leaders and the exact engineering & design blueprint for **RantAI Prisms**.

---

## 1. Benchmark: What Leaders Ship & How They Make It Beautiful

| Platform | Core Output Types | Secret Sauce Behind Visual Quality |
|---|---|---|
| **Claude (Artifacts & Design)** | Interactive React/HTML UI, SVG, Diagrams, Docs (`.docx`), Decks (`.pptx`), Sheets (`.xlsx`), PDFs, Motion | **Frontend Design Skills** (anti-"AI slop" commitment to one aesthetic archetype + typography/spacing rules), **pre-bundled React/Tailwind/Lucide/Recharts**, **targeted `str_replace` edits**, **real file generators** (`docx-js`, `pptxgenjs`, `openpyxl` + LibreOffice formula recalc), and **Chromium screenshot self-critique**. |
| **Vercel v0 & Lovable** | Production React/Next.js Pages & Full-Stack Apps | **Strict curated component primitives (shadcn/ui + Radix + Tailwind)** instead of raw CSS from scratch; **Design System Token injection**; **plan-first** for complex layouts; **auto-fix build loop** capped at 2–3 retries with checkpoint rollback; **AST / `data-rid` visual patching**. |
| **Gamma** | Scrollable Web Decks, One-Pagers, Docs | **Outline-first** flow, **smart visual content blocks** (stat grids, timelines, comparison cards, bento layouts) instead of 2010s bullet-list slides, plus cohesive curated themes with clean `.pptx`/`.pdf` export. |
| **Manus & Genspark** | Research Decks (`.pptx`), Native Excel (`.xlsx`), Reports (`.docx`), Web Pages | **Agentic research → data synthesis → real code execution in sandbox** (Python/Node + Chromium) → **visual screenshot verification** of every slide/page before presenting to the user. |

---

## 2. Diagnosis: Why RantAI's Current Artifacts Look Worse (Audited from Code)

1. **Wrong model routing (Biggest single factor):** `create_artifact` runs on the regular chat model (default `rantai/nano` in `chat-public/service.ts:398`). Small chat models cannot follow complex layout/typography rules reliably.
2. **Zero visual verification ("blind generation"):** `create-artifact.ts` runs only regex/syntax validation (`_validate-artifact.ts`). Blank renders, clipped text, overlapping cards, and broken contrast go straight to the user unseen.
3. **3,662 lines of rigid prompt rules & clunky runtime:**
   - `react.ts` (448 lines) forces Babel-standalone + Tailwind v3 CDN + *window globals with no real ES imports* + zero pre-built UI primitives (working *against* what frontier models were trained on).
   - `slides.ts` (591 lines) locks decks into a rigid JSON schema (`Inter` + dark gradient + bullet lists), producing dated 2014-style PowerPoint slides instead of modern visual storytelling.
4. **Full rewrite on every edit (`update-artifact.ts:46`):** Every minor tweak forces the LLM to regenerate 100% of the file — slow, expensive, and causes constant visual regressions on untouched sections.
5. **12 fragmented types instead of 6–7 polished ones:** Overlapping formats (`html` vs `react`, `markdown` vs `document`) dilute prompt/renderer quality.
6. **No workspace Brand Kit / Design System injection:** Every Prism invents colors and radii from scratch instead of inheriting curated themes or the customer's brand tokens.

---

## 3. The RantAI Prism Architecture (How We Beat "AI Slop")

### 3.1 Consolidate to 7 High-Craft Prism Types

| Prism Type | Replaces | Runtime & Generation Engine | Real Exports |
|---|---|---|---|
| **1. `Page`** *(UI, Landing, Dashboard, App)* | `html` + `react` | **Bundled esbuild/Vite sandbox** with React 18 + Tailwind v4 + **curated 15-component UI kit** (shadcn/Radix primitives) + Lucide + Recharts + Motion + Workspace Brand Tokens. Standard ES `import`s supported natively. | Share link, HTML/React zip |
| **2. `Deck`** *(Presentations)* | `slides` | **2-step flow:** (1) fast slide outline approval/preview → (2) **freeform 16:9 HTML/Tailwind rich visual slides** (asymmetric layouts, stat cards, live charts, editorial typography) verified by Chromium screenshot per slide → exported via `pptxgenjs` / PDF. | `.pptx`, `.pdf`, Share link |
| **3. `Doc`** *(Reports, Proposals, SOPs)* | `markdown` + `document` | Editorial HTML/Prose with live citations, callouts, embedded charts/tables → server-rendered `.docx` (`docx-js`) & print-grade `.pdf` (Chromium). *(Future: direct manual editing.)* | `.docx`, `.pdf`, `.md` |
| **4. `Sheet`** *(Models, Budgets, Data)* | `sheet` | Structured workbook + real formula evaluation (HyperFormula + LibreOffice recalc check for zero `#REF!`/`#DIV/0!`) + auto-charts → real `.xlsx` (`exceljs`/`openpyxl`). *(Future: direct manual editing.)* | `.xlsx`, `.csv` |
| **5. `Visual`** *(Diagrams, Infographics, SVG)* | `svg` + `mermaid` | Brand-styled SVG/HTML infographics and custom-themed Mermaid diagrams (never raw default Mermaid themes). | `.svg`, `.png` |
| **6. `Motion`** *(Explainers, Launch Clips)* | Studio `revideo` | Code-driven motion rendered to MP4 in sandbox + frame/range commenting. | `.mp4`, `.gif` |
| **7. `Code`** *(Scripts / Notebooks)* | `code` + `python` | Syntax-highlighted code & runnable Python/JS sandbox cells. | Raw source |

### 3.2 User-Created Design Systems (`design_systems`, Exact Claude Design Parity)
Users or company brand teams create, iterate, and share reusable **Design Systems** (governed by the same `org | unit | user` RBAC grants) — living as a tab inside **Prisms** (not a separate sidebar menu) and built **100% through a Claude Design-style chat-first studio** beside a live interactive specimen canvas:
- **Claude Design Onboarding & Multi-Source Ingestion (inside the chat builder):**
  1. **Codebase URL (GitHub / GitLab repo)** — CubeSandbox inspects `tailwind.config.*`, `tokens.json`, `globals.css`, and component primitives to extract exact semantic CSS variables, font stacks, radii, and button/card patterns.
  2. **Figma link / `.fig` file / Figma MCP** — Pulls color styles, typography scales, spacing tokens, and component variants directly into structured tokens.
  3. **Website URL** — CubeSandbox renders the target URL in headless Chromium (`CubeEgress` allowlisted profile) and extracts computed palette, display/body font families, border radii, elevations, and SVG logo.
  4. **Brand PDF / font files / `tokens.json`** — Parses brand guideline PDFs, logos, and W3C DTCG token JSON.
  5. **Natural language chat** — Describe or refine any aspect (*"warmer surface, sharper 4px radius, editorial serif display"*) and watch the live specimen update on every turn.
- **Four Synchronized Outputs per Design System (Previewable Live in Studio Tabs):**
  1. **Specimen (Live Preview):** Palette swatches with hex/token names, typography scale, spacing/radius tokens, and real interactive UI components + live Prism card preview (toggleable Dark / Light).
  2. **Tokens (`tokens.css` / W3C DTCG JSON):** Editable semantic variable table (`--ds-bg`, `--ds-surface`, `--ds-accent`, `--ds-radius`, etc.).
  3. **Design Rules (`design-rules.md`):** Auto-generated ruleset (matching Claude Design's `/create-design-system-rules`) encoding layout rhythm, contrast floors, component dos/don'ts, and brand voice so every agent respects the system automatically.
  4. **Drift & Contrast Check:** Automated WCAG AA/AAA contrast audit across every foreground/background token pair plus drift detection flagging any Prism using off-system colors or radii.
- **Runtime Injection:** When any Prism (`Page`, `Deck`, `Doc`, `Visual`) is generated or patched, the selected Design System's `tokens.css`, fonts, logos, and compact `design-rules.md` are injected directly into the CubeSandbox template. The user's chosen model composes with semantic classes (`bg-primary`, `font-display`, `rounded-card`) — eliminating off-brand colors and generic "AI slop" regardless of model tier.

### 3.3 Real Sandbox Engine: Tencent **CubeSandbox** (`Apache 2.0`)
Instead of fragile browser-only Babel-standalone iframes, Prisms run in a real microVM sandbox behind an E2B-compatible interface:
- **Tencent `CubeSandbox`** (`TencentCloud/CubeSandbox`, RustVMM + KVM, Apache 2.0):
  - Dedicated guest Linux kernel per sandbox (true hardware isolation, safe for multi-tenant Cloud and air-gapped On-Premise).
  - **`<60ms` cold start, `<5MB` overhead** — thousands of concurrent sandboxes per node.
  - **`CubeCoW`** (millisecond Copy-on-Write snapshots) — instant clone of pre-baked Prism templates (`Page`, `Deck`, `Doc`, `Sheet`, `Motion`) + instant version rollbacks (`v1 → v2 → v3`).
  - **`CubeVS`** (eBPF network isolation) — zero outbound leakage in strict enterprise/gov installs.

### 3.4 Model-Agnostic Quality Pipeline (Works Great Even on User-Chosen Fast/Local Models!)
We **never force** the user onto a frontier model — the user keeps full control over their chosen model. Instead, **CubeSandbox + Design Systems + Deterministic Guards** lift *any* model's Prism quality by 3–4×:

```text
User Prompt / Pinned Comment (using User's Chosen Model)
   │
   ▼
1. Clone Pre-Baked CubeCoW Template   (<60ms: React 18 + Tailwind v4 + 15 curated shadcn/ui primitives + Recharts/Lucide + pptxgenjs/docx/openpyxl + Chromium/LibreOffice)
   │
   ▼
2. Inject User Design System Tokens   (tokens.css + fonts + logo + ~400-token Design Skill — constrains search space so smaller models compose, not invent CSS)
   │
   ▼
3. Generate or Targeted Patch         (New Prism = build; Revision / "Send to agent" = surgical str_replace / `data-rid` patch — never full rewrite)
   │
   ▼
4. Deterministic Build & Layout Guard (Zero extra LLM cost: Vite/tsc build + LibreOffice formula recalc + Chromium DOM check for blank render, horizontal overflow, overlap, clipping, contrast <4.5:1)
   │
   ▼
5. Concrete Self-Fix (1–2 passes)     (Exact compiler + DOM layout errors — plus optional screenshot if user's model supports vision — fed back to user's model to patch cleanly → ship vN)
```

### 3.5 CubeSandbox Self-Host Ops Spec (Cloud & On-Premise)
- **Host OS & Virtualization:** Linux (`glibc >= 2.31`, Ubuntu 22.04/24.04 or OpenCloudOS 9), `x86_64`/`aarch64` with `/dev/kvm` (or PVM helper where nested KVM is unavailable).
- **Mandatory XFS Volume:** Mount `/data/cubelet` on **XFS with reflink enabled** (`mkfs.xfs -m reflink=1`) — required by `CubeCoW` (`FICLONE`) for O(1) `<60ms` template clones and millisecond version rollbacks.
- **Stateless Control Plane + E2B Drop-In:** `CubeAPI` + `CubeMaster` backed by Redis; our Rust sandbox client speaks the standard **E2B API** (`E2B_API_URL`, `E2B_API_KEY`), so switching between self-hosted CubeSandbox and hosted E2B is a 2-line env change.
- **Network Security:** `CubeVS` (eBPF inter-sandbox isolation) + `CubeEgress` L7 allowlist (zero arbitrary internet egress; blocks SSRF to internal VPCs; URL brand scraper uses a dedicated allowlisted egress profile).

### 3.6 Deterministic Chromium DOM Layout Guard (`$0` LLM Cost)
Executed automatically inside CubeSandbox after every `Page`, `Deck`, or `Doc` build across `1440×900` and `390×844` (or `1280×720` per slide for `Deck`):
1. **Runtime gate:** 0 uncaught JS errors, 0 failed images/fonts.
2. **Overflow gate:** `documentElement.scrollWidth <= clientWidth` (and `scrollHeight <= 720` on every 16:9 slide).
3. **Sibling collision gate:** `getBoundingClientRect()` intersection check across cards, headings, and interactive controls (excluding parent/child containment).
4. **WCAG contrast gate:** Computed text vs effective background ratio (`>= 4.5:1` body, `>= 3.0:1` large text/controls).
5. **Non-blank gate:** Minimum visible text/element coverage check.

Any violation returns exact structured diagnostics (e.g. `slide-3: card-2 overflows bottom by 38px`) to the **user's chosen model** for 1–2 surgical `patch_prism` fixes.

### 3.7 Hybrid Deck Pipeline: HTML/Tailwind → 100% Editable Native `.pptx`
- **Problem:** Raw `PptxGenJS` scripts cause coordinate-math hallucinations on smaller LLMs, while rasterizing HTML slides to PNGs produces uneditable decks.
- **Solution:**
  1. Model generates clean **16:9 HTML + Tailwind** using the active Design System tokens (LLMs excel at Flexbox/Grid).
  2. CubeSandbox renders each slide in Chromium (`1280×720`), passes the **DOM Layout Guard**, and extracts computed `getBoundingClientRect()` + `getComputedStyle()` for every text frame, shape, table, and chart.
  3. Deterministic `dom-to-pptx` / `PptxGenJS` compiler writes **native editable PowerPoint `TextFrame` + `Shape` + `Chart` XML** — zero coordinate hallucination and 100% editable in PowerPoint / Keynote / Google Slides.

### 3.8 Priority Execution Order (Highest Impact per Week)
1. **User Design Systems + Curated 15-Component UI Kit:** Replace 3,662 lines of prompt rules with semantic `tokens.css` injection + curated shadcn/Radix primitives (immediate quality jump on *every* model).
2. **Targeted Patch Tool (`patch_prism`):** Replace full-file `update_artifact` with surgical search/replace + `data-rid` anchoring so comments (*"Send to agent"*) never regress untouched sections.
3. **CubeSandbox Cluster (XFS + KVM) & Pre-Baked `CubeCoW` Templates:** Stand up `CubeSandbox` behind the E2B-compatible Rust client with snapshots for `Page`, `Deck`, `Doc`, `Sheet`, `Motion`.
4. **Deterministic DOM Layout Guard + `dom-to-pptx` + LibreOffice Recalc:** Enforce zero broken builds, zero `#REF!`, zero overflow/contrast failures, and real `.pptx`/`.docx`/`.xlsx`/`.mp4` exports before rendering to the user.
5. **Prism Eval Suite (60 golden prompts across fast, mid, and frontier models):** Score render pass rate, DOM guard pass rate, and visual rubric across all model tiers.
