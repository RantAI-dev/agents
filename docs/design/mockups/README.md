# Screen mockups

Static mockups of the new workspace, built from the design system's tokens and reference
component styles (`vendor/`, copied from agents-cloud `docs/design-system/` at `d842acd`). They fix
layout and behaviour before the React work; they are not the product code.

```
bun scripts/design-mockups.ts      # screens/*.html → dist/*.html (self-contained, offline)
```

Open a file in `dist/` and press `d` to switch light and dark (or add `#dark` to the URL).
`_` files in `screens/` are shared parts, pulled in with `<!--#include _sidebar.html-->`.

| Screen | File |
|---|---|
| New chat (current layout, plus a project picker) | `screens/home.html` |
| Create agent (chat-first, live draft) | `screens/create-agent.html` |
| Agents list | `screens/agents.html` |
| Agent editor (General, Knowledge, Tools, Access, Advanced; Build and Test panel) | `screens/agent-editor.html` |
| Chat answer with citations and the source viewer | `screens/citations.html` |

## What changes from the current app, and why

From the audit of `features/assistants`, `features/knowledge` and `features/conversations` (2026-11-19).
These are deliberate: the old behaviour is a reference, not the spec.

**New chat**
- Keeps the current layout (headline, suggestion chips, composer, key hints). New: a **project
  picker** next to the agent ("Auto in Q3 launch"); a chat started in a project shares its memory
  and files. "No project" is the default.

**Building agents is chat-first**
- "Create agent" opens the **agent builder chat** (today's wizard, kept as the main path). It asks
  short questions with one-tap answers and fills a live draft beside the chat. "Fill in manually"
  and "Open editor" are the escape hatches; nothing is saved until "Create agent" (today "Skip to
  manual" saves an "Untitled Agent").
- In the editor, the side panel's **Build** tab (the default) keeps the builder chat: describe a
  change, it edits the fields and shows what changed. **Test** runs the unsaved draft.

**Copy**
- Short by default: labels, no explanatory subtitles, one-line help only where a setting is not
  obvious. Detail goes in tooltips and docs.

**Agents list**
- Named "Agents", not "Agent Builder". **Chat** is the main action on every card; Edit and the
  menu appear only for agents you can edit (today Duplicate and Delete show to everyone).
- Filters by ownership: All, Mine, Shared with me, Organization. Each card says who shared it and
  your role, and flags problems ("Tool disconnected", "Draft changes").
- Loading uses skeletons and failures use the States component (today: a bare spinner, errors only
  in the console). Tags are no longer created from inside the filter popover.

**Agent editor**
- **Five tabs instead of twelve.** General (identity, instructions, model, opening questions),
  Knowledge, Tools (built-in, connectors/MCP, OpenAPI and workflows in **one list**), Access,
  Advanced (memory, answer length, refused topics, model settings).
- Settings move to where people look for them: sharing to **Access** (was under Deploy), tool
  approval next to **each tool** (was under Guard Rails), "Cite sources" to **Knowledge** (was under
  Guard Rails). The viewer preference auto-scroll leaves the agent; live-chat handoff is removed.
- **Drafts and publishing:** edits are a draft until "Publish v4"; the previous version keeps
  serving. Leaving with unsaved changes asks first. "Skip to manual" no longer saves an "Untitled
  Agent".
- Plain words: "Knowledge" with "Answer only from these sources", not "Enable RAG
  (Retrieval-Augmented Generation)"; no disabled always-on switches; length as Short / Balanced /
  Thorough instead of a mixed response-format list.
- Knowledge is **on by default** (today behind `NEXT_PUBLIC_AGENT_KB_ENABLED`) and each source shows
  its indexing state with a fix ("Retry with OCR").

**Citations**
- Hovering a citation shows the **quoted passage**, document, page and source; "Open at page N"
  opens the document in the side viewer **scrolled to the highlighted passage** (today a card opens
  `/dashboard/files/{id}` in a new tab with no page).
- The source list is vertical and readable; uncited results fold into "N more were searched but not
  used". All copy goes through translations (today "Lihat sumber" and "hal." are hard-coded).

**Navigation**
- **Knowledge** is added under Build. The design system's sidebar has no knowledge entry, but
  knowledge bases are a core feature; this is a proposed addition to the design system.

## Not covered yet

The Knowledge page itself, Workflows, Media library, Admin and Plans & billing, the create-agent
flow (template or "describe it in chat"), phone layouts, and the enterprise variant of these
screens (no credits or plan badges; department instead).

## Taste pass (2026-11-19)

`screens/_taste.html` borrows **shapes and layout** from rantai.dev (the RantAI marketing site,
`RantAI-dev/rantai-page`) and restraint from Linear and Vercel. **Colours are not taken from
rantai.dev**: every colour is still a design-system token (brand blue primary, `primary-subtle` agent
avatars, `muted` icon tiles). If approved, it moves into `tokens.json` and the shadcn components:

| Change | From | Design-system change |
|---|---|---|
| Buttons, chips and segmented controls are **pills** | rantai.dev | `radius-full` on Button, Chip, Tabs |
| **Soft panels** (24px radius) holding **borderless cards** with a hairline and soft shadow | rantai.dev, Linear | `panel` surface (a mix of `muted` and `background`), `radius-3xl` 24px, softer `shadow-md`, hairline border |
| **Eyebrow** labels with a corner marker in `primary` | rantai.dev `Eyebrow` (shape only) | New `Eyebrow` component |
| **Big, tight headlines** (44px / −0.045em on New chat, 30px / −0.035em page titles) | rantai.dev, Linear | Retune `display` and `title-1` tracking |
| **Grey pill status chips**, no icons; colour only for problems or progress | rantai.dev, Linear | Badge variant |
| Fewer borders and badges: one signal per card; lists split by hairlines or spacing | Linear, Refactoring UI | Usage rule in the design-system README |

## Refinement pass (2026-11-27)

Built on the taste pass while staying strictly on `tokens.json` colours:

- **Shell & sidebar:** Uses the RantAI Agents mark (`--logo-ink` + `--brand-sky`), adds a sidebar collapse control, vertical project tree guide lines, a subtle left brand bar on the active nav item, and a compact inset credits meter.
- **Surface depth (light & dark):** Harmonized radii across pills and form inputs (pill search bars, crisp `10px` form controls with accessible borders), plus subtle top-edge specular highlights in dark mode so elevated cards stay legible against `--background`.
- **New chat (`home.html`):** Quiet borderless header, distinct suggestion icons, two-zone composer with an integrated top context strip (`Auto in Q3 launch · Shared memory · 4 files`), and an interactive toggleable project picker so the composer stays unobstructed at rest.
- **Agents (`agents.html`):** Replaces repeated capability pills with quiet dot-separated metadata, reserving coloured status pills (with status dots) strictly for `Draft` and `Disconnected`; adds subtle footer bars and icon-led template cards with terse hints.
- **Create agent (`create-agent.html`):** Live interactive builder chips that update the right-hand draft card in real time; structured spec card with an inset Instructions preview, 2×2 metadata grid, and docked `Try draft` action.
- **Agent editor (`agent-editor.html`):** Aligns the left tabline and right `Build | Test` sub-header to a single 44px horizontal line; docks `Geist Mono` variable chips inside the Instructions editor; groups switches into divided cards; fixes user-bubble contrast in the side panel and adds an expandable inline diff on `View`.
- **Citations (`citations.html`):** Unobstructed default view with interactive citation popovers and live source-viewer switching; structured Sources card with active left accent bar; editorial document viewer with a left-bar callout on the quoted passage and a match counter pill.

