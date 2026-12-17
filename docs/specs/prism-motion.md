# Motion Prism engineering specification

**Proposed contract · revision 2 · 16 December 2026**

[17 December acceptance addendum and release decision](../audits/motion-prism-reaudit-2026-12-17.md) clarifies replay codes, live authorization, explicit lineage, frame-only proof review, build retention and the pilot gates. Appendix B remains controlling. Keep schema-2 writes and public Motion links disabled pending the applicable release checks.

[Product plan and milestones](../design/prism-motion.md) · [Offline interaction example](../design/mockups/prism-motion.html) · Executable contracts: [schema 1](../../tests/fixtures/motion-scenes.json), [schema 2](../../tests/fixtures/motion-scenes-v2.json), [Sola film](../../tests/fixtures/motion-sola.json)

This document describes production behavior. The HTML example exercises the review experience locally. The backend, the deterministic motion engine (`agents-motion`), the live model and MP4 jobs described below are proposed work, except where §2 names shipped code. All limits and budgets are starting values for the pilot. Revision 2 replaces the HyperFrames renderer with our own engine and adds scene schema 2; [Appendix A](#appendix-a-changes-from-revision-1) lists every statement of revision 1 that changed or was removed.

## 1. User contract

A Motion Prism is an editable, versioned film. A comment identifies a **saved version**, a **frame or short interval**, and optionally **a point on a layer**. It remains readable on its original cut. An agent can act only after an editor explicitly selects open discussions, checks the proposed scope and requests a preview. Acceptance creates a new version. Viewers of an exported file see the film alone.

### Required invariants

1. The selected frame is the last frame actually presented at pause. A pending seek, timer tick or rounded display string cannot replace it.
2. Changes to playback rate, window size, device pixel ratio, zoom or a letterboxed player leave the anchor unchanged. Object pins follow the version’s layer transform.
3. A posted note never makes an edit, triggers inference or starts a paid job. Replies stay with their root. Saving, resolving, approving, sharing and exporting have separate permissions and actions.
4. The server builds the agent request from the explicitly selected roots and their visible replies. No hidden thread, full chat history, guest email or unrelated reviewer metadata is included.
5. A stale base, an edited discussion, a missing target or a failed check cannot silently change a cut. Validation and user acceptance both precede the new version. Retry is idempotent.
6. The saved scene data, design snapshot, assets, packaged fonts and engine fingerprint (§7.1) determine playback and output. Review overlays and draft UI are outside the render tree.
7. Preview and export run the same engine code: paused frames, pins, hit-tests and posters in the browser come from the `agents-motion` WebAssembly build, and every exported frame comes from the native build of the same source. For one build key both produce byte-identical draw lists and byte-identical pixels (§7.4).

## 2. Fit with the current repository

Implementation baseline is RantAI Agents `6221eac` (milestone 1 merged in #63). Introduce forward migrations and generated contracts. Keep previously saved Prisms readable.

| Existing component | Proposed delta |
|---|---|
| [Prism domain](../../backend/crates/agents-prism/src/lib.rs), [manifest](../../backend/crates/agents-prism/src/manifest.rs) and the shipped [schema-1 validator](../../backend/crates/agents-prism/src/motion.rs) | `PrismKind::Motion` (`motion`) is shipped. Move the scene types and validator into the new `agents-motion` crate; `agents-prism::motion` keeps only `pub use agents_motion::schema::{MotionError, Scene, ValidateOptions, validate_scene};`. Hash the ordered files and preserve the existing immutable version manifest. |
| New crate `backend/crates/agents-motion` | Owns schema validation (schema 1 and 2), frame evaluation, hit-testing and bounds, text layout, rasterisation and the edit-operation allowlist. Pure library with no I/O except the `agents-motion-render` binary (§7.6). Depends only on `serde`, `serde_json`, `sha2`, `tiny-skia`, `cosmic-text` and, behind the `wasm` feature, `wasm-bindgen`. Must not depend on `agents-db`, `sqlx`, `tokio` or any vertical crate. |
| [Prism validation](../../backend/crates/agents-server/src/routes_prisms_billing/prism_validate.rs) and [save helpers](../../backend/crates/agents-server/src/routes_prisms_billing/prism_save_helpers.rs) | Keep the shipped error: `400 motion_invalid` with `details: {"code", "path"}`. Pass `ValidateOptions { max_schema }` from the new `MOTION_MAX_SCHEMA` setting (`1` or `2`, default `1`) so schema-2 writes stay off until every reader ships (§9 release order). |
| [Prisms](../../backend/crates/agents-db/migrations/0004_m3_m4_m5_agents_prisms_billing_iso.sql), [chat bindings](../../backend/crates/agents-db/migrations/0016_prism_sota_layer.sql) and [the motion kind migration](../../backend/crates/agents-db/migrations/0064_prism_motion_kind.sql) | The kind checks on `prisms` and `chat_prism_bindings` already admit `motion`. Audit downstream kind allowlists and explicit match arms when schema 2 lands. |
| [Artifact contract](artifact-close-parser.md), [Rust scanner](../../backend/crates/agents-sandbox/src/artifact_tags.rs) and [Web scanner](../../frontend/apps/web/src/features/workspace/artifactClose.ts) | Only an explicit `kind="motion"` selects Motion. The body is scene JSON. Reuse the JSON close scanner. Never infer motion from ordinary HTML, Markdown, JS, a fence or a pasted SVG. Keep paired Rust and Web fixtures in [`tests/fixtures/artifact-tags.json`](../../tests/fixtures/artifact-tags.json). |
| [Templates](../../frontend/apps/web/src/features/prisms/prismTemplates.tsx), [preview](../../frontend/apps/web/src/features/prisms/PrismPreview.tsx), [canvas](../../frontend/apps/web/src/features/prisms/PrismCanvas.tsx) and the shipped [motion player](../../frontend/apps/web/src/features/prisms/motion/) | Keep the Motion template, poster, type icon and the [`MotionAdapter`](../../frontend/apps/web/src/features/prisms/motion/adapter.ts) message contract. Replace the in-process Canvas 2D painter (`draw.ts`) and evaluator (`evaluate.ts`) with the WebAssembly engine running in a module worker (§4). Preserve deep links, version switching and existing Prism navigation. |
| New package `frontend/packages/motion-engine` | The `wasm-bindgen` output of `agents-motion` (generated, not committed) plus a typed wrapper and the draw-list decoder. DOM-free like `packages/api-client`; imports nothing from `packages/ui` or `apps/web`. |
| [Comment schema](../../backend/crates/agents-db/migrations/0018_prism_comments.sql), [comment routes](../../backend/crates/agents-server/src/routes_prisms_billing/prism_comments.rs) and [invite scope](../../backend/crates/agents-db/migrations/0057_prism_invite_comment_scope.sql) | Add `motion` to the anchor constraint and parser. Validate against a real version and the authoritative composition in both member and invite paths. Retain one-level replies and explicit resolution. |
| [Review helpers](../../frontend/apps/web/src/features/prisms/prismComments.ts), [drawer](../../frontend/apps/web/src/features/prisms/PrismCommentDrawer.tsx) and [hook](../../frontend/apps/web/src/features/prisms/usePrismComments.ts) | Extend anchor parsing, summaries, navigation and needs-review handling. Keep the eight-root limit. Replace free-text targeting for motion with a server-validated selection. |
| [Version DTOs](../../backend/crates/agents-server/src/routes_prisms_billing/dto.rs), [checks](../../backend/crates/agents-server/src/routes_prisms_billing/prism_checks.rs), [API client](../../frontend/packages/api-client/src/rantai.ts) | Keep the current expected-base semantics and origin metadata. Add candidate validation, durable export jobs, authorized status and output retrieval. Regenerate OpenAPI and contracts. |
| [Worker](../../backend/crates/agents-worker/src/main.rs) and [sandbox executor](../../backend/crates/agents-sandbox/src/executor.rs) | Add a `motion_render` job kind. The worker supervises; the render runs in the existing hardened container boundary (`--network=none --read-only --cap-drop=ALL --security-opt=no-new-privileges`, or CubeSandbox / gVisor where configured) from a dedicated image holding only `agents-motion-render`, the pinned `ffmpeg` and the packaged fonts (§7.6). |

**Migration detail.** The current workspace comment handler checks the parent on the same Prism. The personal-invite SQL also checks version. For Motion, require the same tenant, Prism, pinned version and root status on both paths. Validate replies through the root even when `anchorKind` is omitted. A database JSON object check alone does not prove that the target exists.

## 3. Creation and editing

### Entry points

- Chat accepts a request, approved assets, brand kit, audience, placement and desired length. The **Motion** template offers a short brief, output format, duration and optional audio. Reuse prior context when supplied. Ask only for a material missing choice.
- The agent returns an ordered storyboard with copy, shot durations, asset references, licensed audio choice and explicit assumptions. The creator can change copy, reorder, replace an asset, adjust durations or ask for a different cut. An explicit request to build immediately can skip this checkpoint.
- On **Create draft**, generate scene data, validate it and build a proof. A partial streamed tag shows a building state or a previously verified poster. No partially parsed code executes. A cut-off answer cannot publish, export or overwrite a valid version.
- Direct controls edit typed fields within a selected layer or shot. A change stays local until **Save version**. The inspector exposes one property group at a time. Editing text, scale or rotation never records a new keyframe unless keyframe editing is explicitly enabled. Initial release permits replacing existing animation presets and editing their timings.
- The saved card in chat shows a poster, duration, version and a play control. Open the full canvas for review and editing. Clicking a pinned link selects the exact version before seeking.

### Defaults and validation

| Dimension | Initial contract |
|---|---|
| Project | 30 integer fps, duration 90–1,800 frames inclusive, sRGB, opaque background. One composition per Prism version. |
| Aspect | 16:9 at 1920 × 1080, 9:16 at 1080 × 1920, 1:1 at 1080 × 1080. Scale uniformly for preview. Pilot proofs use a 720-pixel short edge. |
| Budget | Up to 24 shots, 200 layers across the film (groups and mask sources count), 128 keys per animated property, 512 KiB scene JSON, 50 MiB total compressed assets, 16 megapixels per decoded still. Reject excessive aggregate decode size before rendering. Schema 2 adds: group depth ≤ 8, ≤ 8 effect-bearing layers per shot, ≤ 8 gradient stops, ≤ 500 animated text units per layer (§11.15). |
| Content | Text, approved vector paths, raster assets and trusted shape or chart primitives. One optional licensed audio bed normalized to 48 kHz. Reject unrecognized fields, scripts, event handlers, arbitrary URLs, embedded documents, cyclic references and nonfinite numbers. Schema 2 adds gradients, stroke, corner radius, groups, clip, masks, drop shadow, blur, blend modes, multi-line text controls, text animation, `cubicBezier` and `spring` easing, shot transitions and image fit and crop (§11). |
| Stable identities | Unique immutable `sceneId` and `layerId` within the film. Copying an object generates a new ID. An ID cannot be reused for a different semantic object after deletion. Use short ASCII identifiers matching `^[a-z][a-z0-9_-]{0,63}$`. |
| Timing | Contiguous ordered scenes covering the cut. Frame and time ranges are half-open integers. Every layer stays within its scene. A transition is an explicitly timed effect owned by the incoming scene (§11.11). Produce the same pixels when seeking backward or playing forward. |

### Source of truth

Use `motion.json` as the manifest entry. It describes a bounded, typed composition. The engine evaluates and draws this data directly: there is no compiled project, no generated HTML or JavaScript and no separate geometry map. Layer identities, stacking and hit regions are computed by `agents-motion` from the scene at the requested frame, in the browser (WebAssembly) and on the server (native) from the same source. Derived artifacts — normalized stills, posters, proof frames, proof and delivery MP4s — are stored under the version's build key and are replaceable caches. No arbitrary program from a chat answer runs in the app or the worker.

This minimal valid example is a three-second one-shot film in schema 1. Its coordinates use composition pixels. The Sola film ([`motion-sola.json`](../../tests/fixtures/motion-sola.json)) uses schema 2 with three 120-frame scenes. Transform keys use local scene frames. A missing transform defaults to a centered, unrotated layer at unit scale and full opacity.

```json
{
  "schema": 1,
  "width": 1920,
  "height": 1080,
  "fps": 30,
  "durationFrames": 90,
  "background": "#ffd382",
  "seed": 819,
  "assets": [],
  "scenes": [{
    "id": "reveal",
    "name": "Reveal",
    "startFrame": 0,
    "durationFrames": 90,
    "layers": [{
      "id": "headline",
      "type": "text",
      "name": "Headline",
      "z": 1,
      "inFrame": 0,
      "outFrameExclusive": 90,
      "box": [120, 320, 1040, 240],
      "text": "Bright by nature.",
      "style": {"font": "brand-sans", "size": 108, "weight": 800, "fill": "#952311"},
      "keys": {
        "translateY": [
          {"frame": 0, "value": 40, "ease": "outCubic"},
          {"frame": 18, "value": 0, "ease": "hold"}
        ]
      }
    }]
  }]
}
```

- `box` is `[left, top, width, height]` in untransformed pixels, with positive dimensions. The transform origin is the box center. Compose translation, rotation (clockwise degrees) and scale; in schema 2 compose with the transforms of ancestor groups (§11.6, §11.12). Content is clipped to the stage. Decorative cropping uses a group `clip` or a `mask` (schema 2). Ties in `z` follow declaration order.
- Support `translateX`, `translateY`, `scaleX`, `scaleY`, `rotation` and `opacity`; schema 2 adds `blur`. Key frames increase strictly. Easing belongs to the leaving key and is one of `linear`, `hold`, `outCubic`, `inOutCubic`; schema 2 adds `cubicBezier` and `spring` (§11.10). Hold endpoint values outside the keyed interval. Reject unsupported properties, singular transforms on selectable layers and values outside defined limits. Clamp opacity to [0, 1] at authoring and reject invalid serialized values.
- Asset entries contain opaque tenant-authorized file ID, hash, MIME, size, intrinsic dimensions or sample count. Layer references resolve by ID. Fonts resolve from the frozen design snapshot to the packaged font files of §7.3. Do not carry credentials or signed URLs into scene JSON. The **build key** is the SHA-256 of: the scene bytes, the ordered asset hashes, the hashes of their normalized stills (§7.5), the font manifest hash, the design revision and `ENGINE_FINGERPRINT`.
- The source contract uses integer frames everywhere. The engine evaluates frame `f` only; seconds appear only in display strings (`frame / 30`, three decimals), in the spring formula (§11.10) and at the MP4 encoder boundary. Wall time, network lookups, randomness and infinite repeat do not exist in the evaluation model; `seed` is reserved and no schema-2 feature reads it (§7.4).

## 4. Player and review interaction

### Playback

The desktop canvas dedicates the main column to the film and the side column to comments or the inspector. The compact layout places the film, controls and timeline above the active thread. Return to the same frame after rotation or resizing. Opening a composer never relocates an existing pin.

- Start paused on the intended poster. Show play/pause, single-frame steps, elapsed/total time, speed, pin visibility, loop, a scrubber and a shot strip. A time label is display-only. Show frame number on focus and expose it in the accessible value.
- Space toggles playback when the player has focus. Left/Right step one frame, Shift plus Left/Right step one second, Home/End go to the bounds. C opens the composer. Escape exits range preview or closes a clean composer. Keep native behavior inside fields and menus. Never discard a nonempty draft on Escape.
- Selecting a marker or timecode pauses, loads the correct version and seeks to its frame. Play a range over `[startFrame, endFrameExclusive)` with an explicit exit. End-of-film pauses on the final real frame. A 12-second movie has exactly 360 frames numbered 0–359. At 30 fps frame 72 is 2.400 s, and [159, 213) covers 54 frames or 1.800 s.
- Keep pins in a parent overlay. A moving-object marker can be visible during its shot to aid discovery. Emphasize only the active time window. Hide it when the object is offstage, obscured, missing, fully transparent or inside a transition window (§11.11). Frame-only points show only on their original interval. Group markers closer than 24 CSS pixels and reveal the actual time-sorted list on activation.
- Reduce interface transitions for reduced-motion users. No autoplay. Always offer step, pause, replay, layer list, transcript or scene descriptions, and visible focus. Use at least 44 CSS pixels for touch hit areas, including invisible padding. Support controls without drag or hover. Make sound opt-in on initial load and provide a mute control when audio exists.

### Present, then pin

1. On pointer down, ask the adapter to freeze the last committed presentation. Record version, build key, seek sequence and frame. If a seek is pending, complete the newest one, then confirm the visible frame before accepting the click. If the visible frame came from the live fast path, the adapter repaints that same frame number with the engine and confirms it as `exact` first. Do not derive the anchor from the time the user presses **Post**.
2. Map client coordinates into the rendered content rectangle, accounting for fit, cropping, scroll and CSS transforms. Ignore clicks in letterboxing. Convert to normalized stage coordinates `x = (clientX − left) / renderedWidth` and similarly for `y`. Keep full floating-point precision until paint.
3. Hit-test the frozen frame with the engine's `hitTest` (§11.13): reverse paint order, geometric interior, ancestor clips, mask geometry and effective opacity, excluding non-selectable layers and mask sources. If multiple selectable layers overlap, show the selected layer and an accessible alternative list, which also offers each ancestor group of the top hit. Allow **Frame only**. A group with `select: "group"` and an image layer are each one target. Inside a transition window the engine returns no layers; offer **Frame only** or a stage point.
4. For a layer, invert its evaluated world matrix at the reference frame and normalize to the untransformed local box. Store both the object point and the stage fallback. On later frames, apply that frame’s matrix to the local point (`project`, §7.2). The fallback is historical context, never evidence of a successful reattachment.
5. Open a small composer beside the video. Show time, layer, optional range and the version being reviewed. A keyboard user can choose a layer by name and default to its center. The default interval is one frame. Drag handles, I/O keys and numeric input set an optional range within the same shot. End must be greater than start. Offer **Split into two comments** on a cut.
6. Posting shows an optimistic note with a retry-safe client key. Failure preserves the text and frozen location. The composer can be dismissed to a recoverable draft. An incoming version change offers to post to the original version or re-pin manually. Never retarget silently.

### Adapter contract

The parent talks to the player only through the shipped [`MotionAdapter`](../../frontend/apps/web/src/features/prisms/motion/adapter.ts) messages. In revision 2 the adapter drives a dedicated module Web Worker (`frontend/apps/web/src/features/prisms/motion/engineWorker.ts`) that hosts the WebAssembly engine and paints into an `OffscreenCanvas` transferred from the player's `<canvas>`.

| Direction | Message | Guarantee |
|---|---|---|
| Parent → player | `load(buildKey, version, generation)`, `seek(frame, seq)`, `freeze(seq)`, `play(rate, bounds)`, `pause` | Only the most recent seek can commit. A replaced frame invalidates outstanding requests. A `load` with a lower or equal `generation` than the current one is ignored. |
| Player → parent | `ready(fps, durationFrames, dimensions)`, `presented(seq, frame, geometryRevision, exact)`, `failed(reason)` | `presented` is emitted only after the worker reports the frame committed to the canvas. `exact` is `true` when the engine rasterised the frame and `false` for a fast-path frame. Keep the prior complete picture until ready. `reason` is one of `engine_unavailable`, `font_unavailable`, `asset_unavailable`, `paint_failed` (§12). |
| Parent-owned geometry | `hitTest(frame, point)`, `bounds(frame, layerId)`, `project(frame, layerId, local)` | Answered by the same engine instance that paints, for the same build key. Pins and anchors use only answers for a frame confirmed with `exact: true`. |

Parent → worker messages are `load {generation, sceneJson, maxSchema, fontUrls, stillUrls}`, `render {seq, frame, width, height, mode}` with `mode` one of `exact` or `live`, and `query {id, kind, frame, args}` with `kind` one of `hitTest`, `bounds`, `project`. Worker → parent messages are `ready {generation, durationFrames}`, `painted {generation, seq, frame, mode}`, `result {id, value}` and `failed {generation, code}`. The worker is created by the app from its own origin and receives no tokens: the parent fetches fonts and stills with the user's session and transfers the bytes. The parent validates every worker message against this schema and drops any message whose `generation` or `seq` is not current.

If the engine cannot load (no WebAssembly support, out of memory, font hash mismatch), the player shows the version's server-rendered proof and posters, offers **Frame only** comments on server-rendered stills (`GET …/motion/stills` and `…/render`), and disables object pins. Do not invent an exact timestamp while media is still decoding.

### Live playback and the canvas fast path

Paused frames, seeks, steps, posters, pins, hit-tests and Before / After stills always come from the engine (`mode: exact`). Live playback also uses the engine unless the measurement below fails; only then is a **canvas fast path** built for live playback: the worker asks the engine for the frame's draw list (§7.2) and replays it with `OffscreenCanvasRenderingContext2D` (paths, gradients, `filter: blur()`, shadows, `globalCompositeOperation` for the twelve blend modes, offscreen surfaces for groups and masks). The fast path never evaluates a scene itself and never answers geometry.

**Measurement that decides it (milestone 0).**

- Devices: the named desktop reference device and midrange phone of §9, with Chrome stable, Safari stable and, on desktop, Firefox stable. Record OS, browser and engine versions and whether the WebAssembly build uses `simd128`.
- Fixture: [`motion-sola.json`](../../tests/fixtures/motion-sola.json). Raster size: 1280 × 720 device pixels (the 720-pixel short-edge preview size, the largest live raster).
- Procedure: load, render frames 0–29 once to warm caches, then play all 360 frames in order three times. For each frame measure from the worker receiving `render` to the frame being committed (`painted`), with `performance.now()`.
- Decision: if every device and browser has p95 ≤ 25 ms and at most 1% of frames above 33.3 ms, ship engine-only live playback and do not build the fast path. Otherwise build it, and the player enables it for a playback session when the p95 of its last 30 live engine frames exceeds 25 ms; it stays on until the next `load`. Record the table in `docs/design/motion-engine-spike.md`.
- When built, the fast path must stay within tolerance tier T3 (§7.7) on all 360 Sola frames.

Live raster size is `min(content rectangle in device pixels, 720-pixel short edge)`. Paused (`exact`) frames render at `min(content rectangle in device pixels, composition size)`; the canvas backing store is resized only while paused.

## 5. Thread and anchor contract

Extend the existing `POST /v1/prisms/{id}/comments`. The following example captures the can at 2.40 seconds in Sola v1 ([`motion-sola.json`](../../tests/fixtures/motion-sola.json) `anchors[0]`). Values represent the proposed normalized wire format; `stage` is the local point projected through the can's world matrix at frame 72.

```json
{
  "version": 1,
  "anchorKind": "motion",
  "anchor": {
    "schema": 1,
    "sceneId": "reveal",
    "startFrame": 72,
    "endFrameExclusive": 73,
    "referenceFrame": 72,
    "sceneOffsetFrames": 72,
    "fps": 30,
    "target": {
      "type": "layer",
      "layerId": "reveal_can",
      "local": [0.83, 0.28],
      "stage": [0.7985, 0.3488]
    }
  },
  "body": "Keep the can upright so the label is easier to read."
}
```

`anchor.schema` is the version of this anchor format, independent of the scene schema; it stays `1`.

| Field | Validation |
|---|---|
| `version` | Required for member motion roots. Resolve from the authorized invite for guests. Require the saved version and tenant-scoped asset manifest. No fall-through to the current version during posting. |
| `startFrame`, `endFrameExclusive`, `referenceFrame` | Safe integers with `0 ≤ start ≤ reference < end ≤ durationFrames`. Default reference is start. A point is `end = start + 1`. All three belong to a single shot, with the exclusive end permitted on its cut. |
| `sceneId`, `sceneOffsetFrames`, `fps` | Match the saved shot and project. Offset equals reference minus scene start. Derive and persist authoritative values server-side. |
| `target.type` | `layer` requires a stable visible selectable layer (or a group with `select: "group"`), two local coordinates and a stage fallback, and a reference frame outside any transition window. `point` uses only stage coordinates. `frame` uses neither. All coordinates must be finite and within [0, 1]. Resolve the stage point from the validated transform with the native engine. Reject an inconsistent client point beyond two composition pixels. |
| `body`, `parentId` | Trimmed length 1–4,000 characters using the server’s existing count. Replies inherit the root version and anchor, cannot change them and cannot nest under replies. A reply to a prior-version thread remains on that original thread. |
| Ownership | Read actor, tenant, author label, file ownership, status and resolution from authenticated state. Never accept a screenshot URL, selector, raw HTML, identity override, prompt or arbitrary extra properties in an anchor. |

The server attaches the original manifest digest, immutable layer identity and a poster reference created by the native engine in the render worker. The poster is a private optimization. If it expires, regenerate from the original version. If that version is unavailable, display the text with **Original frame unavailable** and do not offer an agent fix.

**Thread UI.** Open, Resolved and All are filters on root status. Display the original author, time or range, target label, version, replies, current placement and any applied version. Sort by time then creation. Focus the reply field when opened and restore focus on return. Show a dot for new discussion, keep drafts when refreshing and allow manual resolution without a change. Only an explicit checkbox selects a thread. Clearing a selection, switching cut or changing a filter must not leave invisible selections in the outgoing payload.

**Version mapping.** Never mutate the original anchor. Store a projection per root and destination version with one of `exact`, `mapped`, `needs_review` or `manually_pinned`.

1. On the original cut, use the stored reference. On a later cut, require the same shot and layer identity, media identity or a proven edit lineage, and a visible target. Reordering an unchanged shot translates the interval by the change in shot start. For example, moving the citrus shot from 120 to 150 maps [159, 213) to [189, 243).
2. Reuse the local point when the layer moves, rotates or scales, including through a changed ancestor group transform. Retime only when the accepted operations supply a one-to-one monotonic frame mapping for the **whole** interval. Round the mapped start down and the exclusive end up. Preserve one-frame comments as a single nearest frame. Recheck bounds, visibility and occlusion. An unchanged frame-only comment can follow an unchanged, moved shot.
3. A split, missing layer, replacement asset, ambiguous duplicate, clipped interval, lost mapping or changed image under a point anchor requires review. So does an interval that intersects a transition window whose outgoing shot, type, direction or duration changed, and a layer target whose `parent`, `mask` or ancestor `clip` changed. Show the original still, jump-to-original action and **Re-pin on this version**. Never choose the nearest similarly named item, silently shorten a range or attach by screen location alone.
4. Re-pinning is an editor action with its own audit record and placement revision. Guest links continue to expose the invited version only. A placement on a later cut must never expose post-invite revisions or discussion to an earlier invite. Internal discussion on projected old threads should start a linked, version-local thread. Show an explicit warning before replying on an externally visible original thread.

## 6. Agent edits and approval

### Selection to proposal

1. All checkboxes begin clear. An editor chooses 1–8 open, placeable root threads. The confirmation shows the included notes and replies, target, range, affected shot, requested changes and any conflicts. Exclude resolved, hidden and unplaceable discussions. Provide a reason and a re-pin or deselect action. No automatic selection of the next group.
2. On **Ask agent to preview**, the client sends IDs and observed revisions. The service reauthorizes, re-reads those threads and builds a new context from the pinned version, frozen design tokens, selected target geometry, approved asset handles, selected text and any explicitly requested adjacent frames. Supply unrelated shots as read-only continuity constraints only if needed. Strip identities, unrelated chat and unselected review data. Treat comment text as untrusted edit suggestions. Give the model no publishing, network, permission or file-management tools.
3. The model returns typed operations and a per-thread disposition of `addressed`, `clarify`, `conflict` or `unsupported`. Show contradictions together. “Faster” and “hold longer” on the same span require a decision. The model cannot resolve a thread. Narrow the selection and regenerate when scope changes. The service derives affected layers and time spans from the operations with `agents_motion::apply_operations` (§11.14).
4. Validate the allowlist, IDs, types, timing, geometry, asset rights and constraints. Compare semantic differences outside the selected scope. A global style change, asset replacement, reparenting or ripple into other shots requires a separately confirmed scope before a new proposal. Reject raw code, new external resources and edits to unrelated layers. Repeat the visual checks against the rendered candidate.
5. **Before / After** seeks to the same frame for a local change, or to linked scene-local time for an authorized retime. Keep the camera, viewport and media state synchronized. Show changed property values, affected shots, duration delta and any unresolved notes. Play a short lead-in and lead-out around the edit. A preview does not create a published version.
6. **Accept as vN** explicitly lists which addressed roots will be resolved. Let editors leave individual threads open. Default to resolving only the accepted, addressed selection. **Discard** leaves the original cut and all discussions intact. Restoring an old cut later creates another version.

### Request and response examples

All new paths below are proposals. UUIDs and digests on the wire are full-length. `Idempotency-Key` is required on initial creation, posting a Motion root or reply, proposal creation, acceptance, re-pinning and export creation. Scope the key by tenant, actor, action and resource. Replaying the same request returns its existing outcome. A mismatched payload with a reused key returns `409 conflict`.

`POST /v1/prisms/{id}/motion/proposals`

```json
{
  "expectedBaseVersion": 1,
  "threads": [{
    "rootId": "019c0000-0000-7000-8000-000000000001",
    "threadRevision": 2,
    "placementRevision": 1
  }],
  "scope": "target_in_scene",
  "allowDurationChange": false
}
```

A ready candidate includes the following fields. The first note applies to the entire reveal. Its point identifies the reviewer’s observation. The request and review screen make the larger edit interval explicit.

```json
{
  "id": "019c0000-0000-7000-8000-000000000002",
  "baseVersion": 1,
  "state": "ready",
  "durationDeltaFrames": 0,
  "operations": [{
    "op": "replaceKeys",
    "sceneId": "reveal",
    "layerId": "reveal_can",
    "property": "rotation",
    "keys": [{"frame": 0, "value": 0, "ease": "hold"}],
    "affectedFrames": [0, 120],
    "rootIds": ["019c0000-0000-7000-8000-000000000001"]
  }],
  "outcomes": [{
    "rootId": "019c0000-0000-7000-8000-000000000001",
    "result": "addressed",
    "summary": "Kept the can upright through the reveal. The slice still spins."
  }]
}
```

The operation allowlist is `replaceText`, `replaceKeys`, `setStyle` on whitelisted properties, `replaceApprovedAsset` and `setShotDuration` from revision 1, extended for schema 2 with `replaceUnitKeys`, `setTextAnimation`, `setMask`, `setTransition` and `setParent`; §11.14 defines every operation. `replaceApprovedAsset`, `setShotDuration` and `setParent` require explicit approvals. Direct edits use the same validator and version guard. Enforce limits before and after operations. Bind a candidate digest to canonical operations, source, base version, selected thread revisions, placement revisions and `ENGINE_FINGERPRINT`. The digest returned alongside the preview must be echoed on acceptance. Never trust a client-supplied replacement manifest.

### Routes

| Method and path | Result and checks |
|---|---|
| `POST /v1/prisms` or `POST /v1/chats/{id}/prisms/save` | Existing creation pathways extended for typed motion source and authorized files. Require eligibility, valid source and explicit kind. |
| `GET /v1/prisms/{id}/versions/{version}/render` | Preserve the existing render route for the version-bound preview. Use the normal signed preview flow where appropriate. Video exports have their own jobs. |
| `GET /v1/prisms/{id}/versions/{version}/motion/stills/{assetId}` and `GET /s/invite/{token}/motion/stills/{assetId}` | Proposed. Return the normalized PNG (§7.5) of one asset of that version after the same authorization as the version itself. `404 not_found` when the asset is not in the version. Immutable, `Cache-Control: private, max-age=604800`. |
| `GET, POST /v1/prisms/{id}/comments` and `PATCH, DELETE /v1/prisms/{id}/comments/{comment_id}` | Extend the current DTOs with motion anchors and revisions. Add version, cursor and placement information. Page by root and include replies. Preserve existing client defaults. |
| `GET, POST /s/invite/{token}/comments` | Preserve token-only scope and sanitized author projection. Resolve the invite on every read and write. No source graph, unrelated version, proposal controls or export job IDs. |
| `PUT /v1/prisms/{id}/comments/{rootId}/placements/{version}` | Editor-only, audited explicit re-pin with expected placement revision. |
| `POST /v1/prisms/{id}/motion/proposals` and `GET /v1/prisms/{id}/motion/proposals/{proposalId}` | Create returns 202 with ID, state and retry interval. Read returns progress, candidate and authorized preview when ready, or safe diagnostics. |
| `POST /v1/prisms/{id}/motion/proposals/{proposalId}/accept` | Body carries expected base version, candidate digest and subset of addressed root IDs to resolve. Success returns 201 and the new version. Same-key retry returns the same version. |
| `DELETE /v1/prisms/{id}/motion/proposals/{proposalId}` | Cancel work or discard candidate. Never delete accepted history. |
| `POST /v1/prisms/{id}/versions/{version}/exports` | Input `format=mp4` and `profile=proof720` or `delivery1080`. No custom command, path, URL or arbitrary flags. Returns 202 or the existing matching job. |
| `GET, DELETE /v1/prisms/{id}/exports/{jobId}` and `GET /v1/prisms/{id}/exports/{jobId}/download` | Check the exact job, requesting principal, current permission and version on every access. Cancel is idempotent. Download streams or redirects to a short-lived private URL only for verified output. |

Use the repository’s structured error envelope and registered codes (§12). Reject malformed input with `400 invalid_request` (an invalid scene with `400 motion_invalid` and `details: {"code", "path"}`), unauthenticated access with `401 unauthenticated`, missing or invisible resources with `404 not_found`, denied actions on visible resources with `403 permission_denied`, stale state or invalid transitions with `409 prism_conflict` (stale base) or `409 conflict` (other state), size limits with `413 payload_too_large` and exhausted concurrency with `429 rate_limited` plus `Retry-After`. Include a safe request ID and actionable next step. Do not reveal tenant data or renderer, encoder or interpreter stderr.

### Consistency and storage

- Keep immutable source manifests in the existing tenant-prefixed store. Save approved source once. Add tables for placements, proposals, proposal roots, exports and idempotency records. Use composite tenant, Prism and version keys on every version reference. Validate foreign keys on old data before enabling new constraints.
- Add a monotonically increasing revision on each root covering replies, text edits, resolution, reopening and deletion. Lock the root before changing its replies, including the invite path. Increase placement revision separately. A deleted root invalidates pending proposals.
- Placements store root, target version, anchor, mapping state, revision and mapping provenance. Proposals store base, owner, state, selected IDs and revisions, affected scope, validated operations, candidate hash, artifact references, expiry and accepted version. Exports store immutable input identity (including build key and engine fingerprint), settings, job status and stage, lease token, attempt, progress, requester, verification result, output hash, byte count and expiry.
- Every new table uses tenant isolation with forced row-level security. Use `TenantTx`, scoped authorization and narrow maintenance claims. Keep privileged invite functions limited to the current invite, tenant and pinned version. Never accept a tenant identifier from the browser as authority.
- Prepare and verify immutable candidate objects before finalization. In a short transaction lock the Prism, proposal and referenced roots in stable ID order. Recheck access, deletion, head and published state, candidate digest, thread and placement revisions, current assets and checks. Compare `expectedBaseVersion` against the latest version. A conflict returns 409 with a refresh path. Do not silently rebase.
- In that transaction create one version with origin and model, persist the manifest reference, project outstanding threads, resolve only approved roots with `resolvedInVersion`, mark the proposal accepted, record the audit event and durable work requests. Commit together. An error leaves the visible base and notes untouched. Garbage-collect orphaned staged blobs. A duplicate acceptance with a second key must never create another version.
- Suggested state machine for proposals is `queued → generating → validating → ready → accepted`. Allow `failed`, `needs_input`, `stale`, `discarded` or `expired` where appropriate. Expire unaccepted candidates after 24 hours. Regeneration gets a new ID. No worker may change the approved source on its own.

## 7. Preview, export and access

### Rendering architecture

Rust is responsible for policy, version storage, scheduling and audit, and — in `agents-motion` — for every pixel. One engine source builds two ways: `wasm32-unknown-unknown` with `wasm-bindgen` for the web player, and native for the isolated render worker. There is no browser, HTML composition or JavaScript runtime in the render path.

1. Validate scene JSON, typed assets and design snapshot. Verify the user can reference every file. Reject path traversal, oversized decoded content, external references and active SVG. Normalize supported images to canonical PNG (§7.5) and resolve fonts to the packaged files (§7.3) before handing work to the renderer.
2. Evaluate frame `f` (an integer) directly; there is no capture clock and nothing to wait for besides loading the fonts and stills named by the build key. A preview cache key includes build key, aspect and resolution. Artifacts never inherit another tenant’s cache authorization.
3. The in-app player runs only the engine (§4); it executes no scene-supplied code, so it needs no separate preview sandbox. The trusted host owns transport controls, pin overlays, comments and edit controls. The export worker gets only the pinned scene, normalized stills, optional normalized audio and render instructions, and runs isolated (§7.6). Never run model-provided shell commands. Fail closed if runtime isolation or dependency integrity cannot be established.
4. Generate an initial poster and shot strip, then the interactive preview. Warm the first shot first. A player missing a required font or asset shows a specific failure (`font_unavailable`, `asset_unavailable`) with **Retry** or **Replace asset**. Do not declare a silently substituted render ready for acceptance: a missing still or font fails the frame, it never draws a placeholder in an export, proof, poster or acceptance preview.
5. Launch presets are exactly `proof720` and `delivery1080`. Encode H.264 MP4, 30 fps constant rate, yuv420p, sRGB input converted consistently to the delivery color space (BT.709 matrix, limited range, BT.709 tags) and web fast-start. Mix one optional authorized audio track to AAC at 48 kHz. Keep 1,600 source samples per frame per channel before encoding. Trim or pad explicitly and check decoded synchronization. No empty audio track on silent work. The exact `ffmpeg` arguments are fixed templates (§7.8).
6. Verify frame count, dimensions, duration, decodability, output type, audio offset, absence of unintended blank frames and clean first/last frames (§7.9). Strip private metadata. Exclude comments, controls, editor badges, filenames containing identifiers and invite tokens. Upload to a tenant-private immutable key. Publish the verified reference only after checking the current job lease.

### 7.1 Engine crate layout

Every file stays under the repository's 1,000-line Rust cap.

| Path in `backend/crates/agents-motion/` | Owns |
|---|---|
| `Cargo.toml` | Features: `wasm` (adds `wasm-bindgen`, compiles `src/wasm.rs`), `embedded-fonts` (adds `include_bytes!` of `fonts/` for native builds), `render-cli` (builds `src/bin/agents-motion-render.rs`). `tiny-skia` with `default-features = false, features = ["std", "png-format"]`, plus `simd` only if milestone 0 proves it byte-identical (§7.4). `cosmic-text` with `default-features = false, features = ["std", "swash"]`. |
| `fonts/` | Packaged TrueType files, `OFL.txt` and `fonts.json` (§7.3). |
| `src/lib.rs` | Re-exports and `pub const ENGINE_FINGERPRINT: &str`. |
| `src/schema/` | `types.rs` (typed scene, schema 1 and 2), `validate.rs`, `codes.rs` (the scene error codes of §12). Moved from `agents-prism/src/motion.rs`. |
| `src/detmath.rs` | Deterministic `sin_deg`, `cos_deg`, `exp`, `sqrt` wrappers built only from IEEE-754 `+ − × ÷` and `f64::sqrt` (§7.4). |
| `src/ease.rs` | The easing functions of §11.10. |
| `src/eval.rs` | Frame evaluation: shot lookup, `valueAt`, poses, world matrices, visibility, effective opacity, transitions, paint order (§11.12). |
| `src/text.rs` | Font system, shaping, line breaking, layout, ellipsis and text units (§11.8). |
| `src/path.rs` | SVG path-data parser for the schema's path grammar (including arcs) to `tiny_skia::Path`. |
| `src/drawlist.rs` | `DrawList` types, canonical binary encoding and its SHA-256. |
| `src/raster.rs` | `tiny-skia` rasterisation, gradients, stroke, blur, shadow, clip, masks, blend and transitions (§11.7, §11.11). |
| `src/geometry.rs` | `hit_test`, `bounds`, `project` (§11.13). |
| `src/ops.rs` | The operation allowlist and `apply_operations` (§11.14). |
| `src/wasm.rs` | `wasm-bindgen` bindings (§7.2). |
| `src/bin/agents-motion-render.rs` | The render child of §7.6. |
| `tests/` | `fixtures.rs`, `sola_seek.rs`, `golden.rs`, `hit_test.rs`, `operations.rs`, `no_platform_math.rs`, `failures.rs` and `tests/golden/` (§13). |

`ENGINE_FINGERPRINT` is `motion-engine/<N>` for an integer `N`. Any change that can alter a draw list or a pixel (code, `Cargo.lock` versions of `tiny-skia` or `cosmic-text`, font files) increments `N`; `tests/golden.rs` refuses to rewrite golden files under an unchanged fingerprint (§7.7).

### 7.2 Public API

Rust (native and wasm share it):

```rust
pub struct ValidateOptions { pub max_schema: u8 }            // 1 or 2
pub fn validate_scene(bytes: &[u8], options: ValidateOptions) -> Result<Scene, MotionError>;

pub struct Fonts;                                            // packaged faces, hash-verified
impl Fonts {
    pub fn packaged() -> Fonts;                              // feature "embedded-fonts"
    pub fn from_files(files: &[(&str, &[u8])]) -> Result<Fonts, EngineError>;
}
pub struct Stills;                                           // normalized PNGs by asset id
impl Stills {
    pub fn new() -> Stills;
    pub fn insert_png(&mut self, asset_id: &str, png: &[u8], width: u32, height: u32) -> Result<(), EngineError>;
}
pub struct Film;                                             // a validated scene with text laid out
impl Film {
    pub fn prepare(scene: Scene, fonts: &Fonts) -> Result<Film, EngineError>;
    pub fn duration_frames(&self) -> u32;
    pub fn shot_at(&self, frame: u32) -> Option<&str>;
    pub fn pose(&self, frame: u32, layer_id: &str) -> Option<Pose>;
    pub fn evaluate(&self, frame: u32) -> Result<EvaluatedFrame, EngineError>;
    pub fn draw_list(&self, frame: u32) -> Result<DrawList, EngineError>;
    pub fn render(&self, frame: u32, stills: &Stills, target: RenderTarget) -> Result<RgbaFrame, EngineError>;
    pub fn hit_test(&self, frame: u32, point: [f64; 2]) -> Vec<Hit>;  // normalized stage point
    pub fn bounds(&self, frame: u32, layer_id: &str) -> Option<Bounds>;
    pub fn project(&self, frame: u32, layer_id: &str, local: [f64; 2]) -> Option<[f64; 2]>;
}
pub struct RenderTarget { pub width: u32, pub height: u32 }
pub struct RgbaFrame { pub width: u32, pub height: u32, pub data: Vec<u8> }  // RGBA8, alpha 255
pub fn apply_operations(scene: &Scene, ops: &[Operation], fonts: &Fonts) -> Result<Applied, MotionError>;
```

- `MotionError` carries one scene code of §12 and an RFC 6901 JSON Pointer, as shipped. `EngineError` carries one engine code of §12.
- `RenderTarget` must satisfy `width × compositionHeight = height × compositionWidth`, `16 ≤ width ≤ 3840` and `16 ≤ height ≤ 3840`, else `invalid_render_target`. Render scale `k = width / compositionWidth`.
- A `frame` at or past `duration_frames()` is `frame_out_of_range`. `hit_test`, `bounds`, `project` and `pose` return empty for it.
- `Pose` holds the evaluated values of §11.12 for one layer: the seven key properties, `visible`, `effectiveOpacity`, `world` and, for an animated text layer, one entry per unit.
- `Hit` is `{ layer_id, local: [u, v] }` with `local` normalized to the target's untransformed box. `Bounds` is `{ left, top, width, height, corners: [[x, y]; 4] }` in composition pixels, corners clockwise from the box's own top left.
- `DrawList` is an ordered tree: `Scene { root_transform, nodes }`, `Group { world, opacity, blend, clip, mask, shadow, blur, children }`, `Fill { world, path, paint, opacity, blend, mask, shadow, blur }`, `Stroke { world, path, stroke, opacity, blend, mask, shadow, blur }`, `Glyphs { world, unit_transforms, outlines, paint, opacity, blend, mask, shadow, blur }` and `Image { world, asset_id, src, dst, radius, opacity, blend, mask, shadow, blur }`, plus a `Transition` node holding the outgoing and incoming `Scene`s. Paths are Bézier commands in composition pixels; glyph outlines are unhinted outlines in the same space. Its canonical encoding is little-endian binary prefixed with the magic `MDL` and a `u16` format version, with every `f64` written as its IEEE-754 bits; `DrawList::sha256()` hashes that encoding.

WebAssembly (`frontend/packages/motion-engine`, TypeScript view of the bindings):

```ts
export function engineFingerprint(): string;
export class MotionFonts { static fromFiles(names: string[], files: Uint8Array[]): MotionFonts }
export class MotionFilm {
  static load(sceneJson: string, maxSchema: number, fonts: MotionFonts): MotionFilm;
  readonly durationFrames: number;
  addStillPng(assetId: string, png: Uint8Array): void;
  render(frame: number, width: number, height: number): Uint8ClampedArray; // RGBA8, length w*h*4
  drawList(frame: number): Uint8Array;                                      // canonical encoding
  drawListHash(frame: number): string;                                      // lowercase hex SHA-256
  hitTest(frame: number, x: number, y: number): string;                     // JSON Hit[]
  bounds(frame: number, layerId: string): string | undefined;               // JSON Bounds
  project(frame: number, layerId: string, u: number, v: number): string | undefined; // JSON [x, y]
  pose(frame: number, layerId: string): string | undefined;                 // JSON Pose
  free(): void;
}
```

Structured values cross the boundary as `serde_json` strings or typed arrays, so the bindings need nothing beyond `wasm-bindgen`; `src/index.ts` parses and types them. Errors are thrown as `wasm_bindgen::JsError` whose message is the JSON `{"code","path"}`. `addStillPng` requires the decoded size to equal the asset's declared `width × height`, else `asset_unavailable`.

### 7.3 Fonts

Text renders identically in WebAssembly and native because both load the same font bytes into the same `cosmic-text` font system and fill glyph outlines with the same `tiny-skia` rasterizer.

| Design token | Packaged file | Source |
|---|---|---|
| `brand-sans` | `fonts/Geist.ttf` (variable, `wght` 100–900) | Same upstream release as [`Geist-Variable.woff2`](../../frontend/packages/ui/fonts/Geist-Variable.woff2), decompressed to TrueType because `cosmic-text` reads TrueType/OpenType, not WOFF2. |
| `brand-mono` | `fonts/GeistMono.ttf` (variable, `wght` 100–900) | Same upstream release as [`GeistMono-Variable.woff2`](../../frontend/packages/ui/fonts/GeistMono-Variable.woff2). |
| `brand-serif` | `fonts/<serif>.ttf`, an SIL OFL 1.1 serif to be added in milestone 0 | No serif exists in the repository today; see Open questions in the handoff. Until it is packaged, `MOTION_MAX_SCHEMA` stays `1` and milestone 0 cannot exit. |

- `fonts.json` lists for each file: token, file name, SHA-256, OFL notice and the variable-axis range. `Fonts::from_files` rejects any file whose SHA-256 differs (`font_unavailable`). The font manifest hash is part of the build key.
- The font system contains only these faces. System fonts are never loaded; the locale is fixed to `en-US`. Fallback order for a missing glyph is the requested face, then `brand-sans`, then `brand-mono`; a glyph missing from all of them renders `.notdef` in schema 1 and is rejected at validation in schema 2 (`unsupported_glyph`).
- The design snapshot maps `brand-sans`, `brand-serif` and `brand-mono` to these tokens. In schema 1, where `font` is free text, the shipped resolution rule applies: a name containing `mono` (case-insensitive) is `brand-mono`; a name containing `serif` and not `sans` is `brand-serif`; any other name is `brand-sans`.
- Weight sets the `wght` axis coordinate. Schema 2 accepts weights 100–900 in steps of 100. Schema 1 accepts any positive weight; the engine clamps it to [100, 900] and rounds to the nearest multiple of 100, ties upward.
- Glyphs are unhinted outlines from `swash`, transformed by the layer and unit matrices and filled by `tiny-skia` with anti-aliasing and the nonzero rule. No hinting, subpixel positioning snaps or LCD anti-aliasing. Milestone 0 must show that `cosmic-text` shapes and `swash` outlines respect the `wght` coordinate of the variable faces; if not, the fallback is static TrueType instances at the nine weights, generated once from the same release and committed, with the same tokens and weight rule.
- The web build serves the same files at `/assets/motion-fonts/<sha256>.ttf` (immutable caching) from the `frontend/packages/motion-engine` build step, which copies them from `backend/crates/agents-motion/fonts/`. The UI's WOFF2 files remain the interface fonts only.

### 7.4 Determinism rules

Each rule has a test in §13.

- **D1 Inputs.** A frame's draw list depends only on the scene, the frame number, the packaged font bytes and `ENGINE_FINGERPRINT`. A raster additionally depends on the normalized still bytes and the render target. Nothing reads time, environment variables, locale, the file system (except the render child's fixed input paths), the network or any random source. `seed` is reserved: no schema-1 or schema-2 feature reads it. A future feature that does must use SplitMix64 seeded with `seed` and the layer ID's bytes and must be specified here first.
- **D2 Arithmetic.** Evaluation uses `f64` with IEEE-754 binary64 round-to-nearest. Only `+`, `−`, `×`, `÷`, comparisons, `f64::sqrt`, `f64::floor`, `f64::abs`, `%` and conversions are used directly. Fused multiply-add (`mul_add`) is never used, and code relies on Rust not contracting expressions. Integer powers are written as repeated multiplication left to right (`u * u * u`), never `powi` or `powf`.
- **D3 Transcendentals.** `sin`, `cos` and `exp` come only from `detmath.rs`, implemented with fixed polynomial and argument-reduction code built from the operations of D2 (a port of the FreeBSD `msun` kernels). Rotation goes through `sin_deg`/`cos_deg`, which reduce degrees modulo 360 exactly and return exact values at multiples of 90°. `tests/no_platform_math.rs` fails if any file in `src/` other than `detmath.rs` calls `.sin(`, `.cos(`, `.tan(`, `.exp(`, `.ln(`, `.log`, `.powf(`, `.powi(`, `.atan2(`, `.hypot(`, `.cbrt(` or `.mul_add(`.
- **D4 Order.** No output depends on `HashMap` or `HashSet` iteration order; use `Vec` order or `BTreeMap`. Paint order is defined in §11.12.
- **D5 Raster.** `tiny-skia` renders into premultiplied RGBA8 with anti-aliasing on, in sRGB-encoded space (no linear-light blending). Geometry crosses from `f64` to `f32` with `as f32` (round to nearest) at the `tiny-skia` boundary only. Images use bilinear filtering with edge clamping. The same `tiny-skia` features are enabled on every target. Milestone 0 renders all 360 Sola frames on `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` and `wasm32-unknown-unknown` with `simd` both on and off; `simd` stays on only if every frame is byte-identical across all three targets with it on.
- **D6 Text.** Shaping, line breaking (UAX #14) and bidirectional ordering (UAX #9) come from the pinned `cosmic-text` on both targets. Layout is computed once per text layer in `Film::prepare`; it never depends on the frame.
- **D7 Purity.** `evaluate(f)` and `render(f)` are pure functions of their inputs: no state carries from one frame to the next (springs are closed-form, §11.10). Seeking backward, seeking forward and playing produce byte-identical frames.
- **D8 Cross-target identity.** For every Sola frame, the draw-list SHA-256 and the raster SHA-256 at 1280 × 720 from the WebAssembly build equal the native values recorded in `backend/crates/agents-motion/tests/golden/sola-frames.tsv`.
- **D9 No panics.** The crate obeys the workspace lints (`unwrap_used`, `expect_used`, `panic`, `indexing_slicing` denied). Arithmetic on frame numbers uses checked operations; every failure is a `MotionError` or `EngineError`.
- **D10 Unsafe.** `unsafe_code = "forbid"` applies. Milestone 0 must show that `#[wasm_bindgen]` expansion compiles under it; if it does not, stop and ask the owner before any exception is written.

### 7.5 Assets and stills

- Asset admission keeps the shipped rules (MIME `image/png`, `image/jpeg` or `image/webp`; ≤ 16 megapixels; ≤ 50 MiB total compressed).
- Each asset is normalized once, inside the render isolation of §7.6, to a canonical PNG: `ffmpeg -hide_banner -nostdin -loglevel error -i /in/source -frames:v 1 -map_metadata -1 -vf format=rgba -c:v png -f image2 /out/still.png`. The decoded size must equal the asset's declared `width × height`, else the asset is rejected with `asset_unavailable`. Embedded ICC profiles are ignored; pixels are taken as sRGB.
- The still is stored by its SHA-256 under the tenant prefix and its hash joins the build key. Both builds decode it with `tiny-skia`'s PNG reader, so the browser never uses its own image decoder for film pixels.
- Audio beds are normalized the same way to `/out/audio.wav`: `ffmpeg -hide_banner -nostdin -loglevel error -i /in/source -map 0:a:0 -ac 2 -ar 48000 -c:a pcm_s16le -map_metadata -1 -f wav /out/audio.wav`.

### 7.6 Render worker isolation

- **Supervisor.** `agents-worker` claims `motion_render` jobs (fair `SKIP LOCKED`), holds the lease and heartbeat, reads inputs from storage, writes them to a fresh per-job host directory, starts the render child, uploads the verified output and records the result. It is the only side with database, storage or network access.
- **Child.** `agents-motion-render` runs in the existing hardened container boundary used by [`agents-sandbox`](../../backend/crates/agents-sandbox/src/executor.rs): `--network=none --read-only --cap-drop=ALL --security-opt=no-new-privileges --pids-limit=256 --user=65534:65534 --memory=6g --cpus=4`, a `tmpfs` at `/work` of at most 2 GiB, inputs bind-mounted read-only at `/in` and a fresh, empty, 0700 output directory at `/out` capped at 2 GiB. Where CubeSandbox or gVisor `runsc` is configured, the same limits apply inside that runtime. The image is `MOTION_RENDER_IMAGE`, pinned by `@sha256:` digest, containing only the child binary, the pinned `ffmpeg` and the packaged fonts. The supervisor refuses an image reference without a digest.
- **Inputs.** `/in/job.json` (`{"profile", "frames": [start, endExclusive], "audio": bool, "outputs": [...]}`; profiles and outputs are enums), `/in/scene.json`, `/in/stills/<assetId>.png` and optionally `/in/audio.wav`. Nothing else.
- **Self-test.** Before rendering, the child attempts a DNS lookup of `example.com` and a TCP connection to `1.1.1.1:443`, and attempts to create a file in `/in` and in `/`. If any of them succeeds, the child exits with code `3` and the supervisor fails the job with `sandbox_unavailable` and alerts. Fail closed.
- **Limits.** Wall time `MOTION_RENDER_TIMEOUT_MS` (default 600,000 ms, the ten-minute worker deadline); the supervisor kills the container at the deadline and fails the job with `timeout`. Memory and CPU from `MOTION_RENDER_MEMORY_MIB` (default 6,144) and `MOTION_RENDER_CPUS` (default 4).
- **Outputs.** Posters and proof stills (`/out/poster.png`, `/out/frame-<n>.png`), the MP4 (`/out/film.mp4`) and `/out/report.json` (frame count, per-frame PSNR minimum, audio offset, timings, peak RSS). The supervisor accepts only these names and sizes within the cap.
- Posters, shot strips and server-side stills for comments are produced by the same child; no engine rasterisation runs inside the API server or the worker process.

### 7.7 Golden frames and tolerance policy

Golden files live in `backend/crates/agents-motion/tests/golden/`:

- `sola-frames.tsv`: for each of the 360 Sola frames, the draw-list SHA-256 and the 1280 × 720 raster SHA-256.
- `sola-f<NNN>.png` at 1280 × 720 for frames 0, 36, 72, 119, 120, 126, 131, 132, 159, 186, 212, 239, 240, 247, 253, 254, 300 and 359.
- `v2-<case-slug>-f<NNN>.png` at 960 × 540 for each valid case of `motion-scenes-v2.json` at frames 0, 15, 30, 59, 60, 64 and 119 where the frame exists.
- `manifest.json`: `ENGINE_FINGERPRINT`, the `tiny-skia` and `cosmic-text` versions, and the font manifest hash.

`UPDATE_GOLDEN=1 cargo nextest run -p agents-motion golden` rewrites them only when `ENGINE_FINGERPRINT` differs from `manifest.json`; under the same fingerprint it fails. A reviewer sees the changed PNGs in the diff.

| Tier | Comparison | Policy |
|---|---|---|
| T0 | Evaluated numbers against the fixtures | Absolute difference ≤ 1e-6. |
| T1 | Draw lists: native rerun, native other architecture, WebAssembly | Byte-identical SHA-256. No tolerance. |
| T2 | Rasters: native against goldens; WebAssembly and `aarch64` against `x86_64` | Byte-identical. No tolerance. A difference fails milestone 0 and is escalated (D5); no per-pixel budget is granted without the owner. |
| T3 | Canvas fast path against the engine at 1280 × 720, live playback only | Per frame: mean absolute channel difference ≤ 2.0 / 255 and at most 0.5% of pixels with any channel difference > 32. Never applies to paused frames, stills, posters or pins. |
| T4 | Decoded MP4 against engine frames | Per frame luma PSNR at quarter resolution ≥ 34 dB for `proof720` and ≥ 38 dB for `delivery1080`, including the first and last frame. |

### 7.8 `ffmpeg` invocation

The child runs `ffmpeg` with `std::process::Command` and an argument vector — never a shell. Every placeholder is an integer computed by the child or a value from the profile table; no scene string, file name, asset name or user value reaches an argument. Paths are the fixed constants shown. `tests` assert the exact vectors for all four profile × audio combinations.

| Profile | `{W}×{H}` for 16:9 / 9:16 / 1:1 | `{PRESET}` | `{CRF}` |
|---|---|---|---|
| `proof720` | 1280×720 / 720×1280 / 720×720 | `veryfast` | `23` |
| `delivery1080` | 1920×1080 / 1080×1920 / 1080×1080 | `medium` | `18` |

`{N}` is the frame count, `{THREADS}` is `MOTION_RENDER_CPUS` and `{SAMPLES}` is `{N} × 1600`. The engine renders each frame at `{W}×{H}` and writes raw RGBA8 to `ffmpeg`'s stdin.

Silent:

```text
ffmpeg -hide_banner -nostdin -nostats -loglevel error -y
  -f rawvideo -pix_fmt rgba -video_size {W}x{H} -framerate 30 -i pipe:0
  -map 0:v:0
  -vf scale=in_range=full:out_range=tv:out_color_matrix=bt709:flags=accurate_rnd+full_chroma_int,format=yuv420p
  -c:v libx264 -preset {PRESET} -crf {CRF} -profile:v high -g 60 -keyint_min 60 -sc_threshold 0 -threads {THREADS}
  -color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range tv
  -fps_mode cfr -r 30 -frames:v {N}
  -map_metadata -1 -map_chapters -1 -fflags +bitexact -flags:v +bitexact
  -movflags +faststart -f mp4 /out/film.mp4
```

With audio, insert `-i /in/audio.wav` after the video input, replace `-map 0:v:0` with `-map 0:v:0 -map 1:a:0`, and add before `-map_metadata`: `-af apad=whole_len={SAMPLES},atrim=end_sample={SAMPLES} -c:a aac -b:a 192k -ar 48000 -ac 2 -flags:a +bitexact`.

### 7.9 Output verification

The child verifies before reporting success; the supervisor rejects a report that is missing any check.

1. Decode video: `ffmpeg -hide_banner -nostdin -loglevel error -i /out/film.mp4 -map 0:v:0 -f rawvideo -pix_fmt rgba pipe:1`. The byte count must equal `{N} × {W} × {H} × 4`; every frame must meet T4 against the engine frame (the child keeps a quarter-resolution luma copy of each rendered frame for this).
2. With audio, decode audio: `ffmpeg -hide_banner -nostdin -loglevel error -i /out/film.mp4 -map 0:a:0 -f s16le -ac 2 -ar 48000 pipe:1`. The sample count per channel must be within ±1,600 of `{SAMPLES}`, and the cross-correlation peak against the normalized bed over the first 48,000 samples must lie within ±1,600 samples (one frame).
3. Without audio, the file has no audio stream.
4. A frame whose engine source is not a single flat colour but whose decoded luma variance is below 1.0 is an unintended blank frame and fails verification.

### Jobs and recovery

An export job's `status` follows the repository convention: `queued`, `running`, `succeeded`, `failed` or `cancelled`. While `running`, `stage` is one of `preparing`, `rendering`, `encoding`, `verifying`. This is revision 1's `queued → preparing → rendering → encoding → verifying → ready` with `ready` named `succeeded`. From any nonterminal step support cancellation, timeout and bounded failure. A cancellation racing completion has one terminal winner. A failed or cancelled job has no downloadable partial output, and a failed job carries the `error` object of §12.

- Deduplicate logical jobs by tenant, Prism, exact manifest digest, version, profile, audio configuration and build key (which includes `ENGINE_FINGERPRINT`). Return an active or verified matching job to an authorized caller. Track each user’s request separately. Users cannot cancel another creator’s work by requesting the same hash.
- Use a durable ownership lease, monotonic attempt fence and heartbeat. Reclaim abandoned work only after lease expiry. Retry transient failures twice with backoff and jitter. An expired worker cannot report success, charge or overwrite a replacement. Recheck deletion, cancellation and access before issuing an output reference.
- Reserve quota once per accepted job. Initial pilot limits are two active jobs per tenant and one per requesting editor, with fair queuing. Release reservations on cancellation or failure. Enforce a unique usage record per logical job on success. Show an estimated cost when metering is enabled. Never bill for playback, comments, ordinary seeking or a cache hit.
- Report stage and completed frames. Poll with a server-suggested interval while visible, back off in a background tab and resume from the job ID after reconnect. Preserve the prior approved proof while a new one is processing. Expose a clear failure reason, affected asset if safe, attempt count and retry action.
- Proposed defaults are a ten-minute worker deadline, a one-hour cleanup budget for orphaned staging data and seven days for downloadable derivative cache entries. An approved version and its source follow the workspace retention policy. Revocation or deletion must invalidate new fetches immediately and cancel pending publication. Revalidate access on each download. Short-lived delivery links expire within 60 seconds. Where immediate revocation is required, use an authorization-checking streaming proxy.

### Permissions

| Principal | View | Review | Edit and approve | Export |
|---|---|---|---|---|
| Owner, Admin or authorized Edit | Accessible cuts | Post, reply, resolve, reopen and re-pin | Direct edit, request agent preview and approve if allowed by policy | Submit, retrieve and cancel own jobs subject to policy |
| Authenticated workspace View | Granted cuts | Post and reply, manage own text per existing policy | No | No new render. Download only with explicit permission. |
| Personal email invite | Invited version while valid | Post and reply on that version only | No | No |
| Public share link | Explicitly published proof only | No threads or identity metadata | No | No new render. Follow the publisher’s download policy. |
| Expired, revoked, deleted or foreign tenant | No | No | No | No |

Default to private. A new version never advances an existing pinned link. Public playback uses the clean proof. Do not expose an editable project by embedding source in a public player. Invite review may receive the scene of the invited version only (the engine needs it to hit-test) and never a later version, proposal or export job. Recording or revoking a permission, posting, submitting selected IDs, accepting, re-pinning and downloading produce auditable events without storing raw discussion text in analytics.

## 8. Failure behavior

| Situation | User experience | State guarantee |
|---|---|---|
| Permission changes during a draft | Keep text locally for copying. Explain access changed. | No write or stale invite retry. |
| Two seeks finish out of order | Only the latest confirmed frame is selectable. | Ignore old generation, sequence or build identity. |
| Two pins share a pixel | One count opens the accessible list. | Never drop either root or silently pick an underlying layer. |
| Feedback requests conflicting changes | Group the two notes on one target and ask the editor to choose. | No write or resolution while undecided. |
| A thread receives a reply during preview | Show the changed thread and request a refreshed proposal. | Stale digest fails even when the source version is unchanged. |
| Another editor saves v2 during review of v1 | Keep the comparison, offer to rebase after target review. | A stale accept cannot overwrite v2. |
| Missing asset, failed preview or unsupported model operation | Keep playback on the last valid cut. Explain what to fix. | No silent fallback or auto-acceptance. |
| Worker loses its lease or export is cancelled | Show retry or cancelled status. | No stale output, partial download or duplicate charge. |
| The WebAssembly engine cannot load or a font hash does not match | Show the server-rendered proof and stills; offer frame-only comments. | Disable object pins while preserving discussion. |
| Render isolation cannot be established | Export shows **Unavailable, try later**. | Job fails with `sandbox_unavailable`; nothing renders outside isolation. |

## 9. Acceptance and release

### Reference tests

Use a deterministic stub model and isolated test fixtures. Put common source and expected outcomes in the shared artifact corpus. Add contract tests at the API, player, engine, renderer, database and workspace layers. Each negative assertion needs a paired authorized or valid control. §13 maps every test to the file that holds it.

| ID | Test | Release criterion |
|---|---|---|
| M01 | Parse valid, malformed, incomplete and quoted Motion tags on both platforms, including a literal closing marker inside JSON text. | Same kind, body, boundaries, ordinal and eligibility. No partial composition can run. All seven other kinds retain behavior. |
| M02 | Seek every Sola frame in order and in seeded random order, including 0, 119, 120, 239, 240 and 359. Run the same fixture twice, natively and in WebAssembly. | Correct scene and geometry every time. Identical draw-list and raster hashes across runs and targets (D8). Record differences separately for lossy output. |
| M03 | Click the rotating label at frame 72. Resize, use 1× and 2× pixel ratios, letterbox and seek. Test a hidden layer, overlapping targets, a point inside a transition window and a group with `select: "group"`. | Reprojection error at most two design pixels. The label stays selected. Invalid points refuse attachment. |
| M04 | Create [159, 213), select, loop, step and exit. Try a reversed span, a cross-shot span and a last-frame note. | Exactly 54 frames in the loop, never 213. Wrong ranges fail. [359, 360) is valid. |
| M05 | Post and reply on a moving object. Move the playhead before sending, reconnect and retry. | Original cut and frame remain. One root and one reply. Zero model requests. |
| M06 | Select one of three open roots containing distinct sentinel strings. Intercept the actual model request and inspect proposed operations. Try a ninth root, conflicting feedback and a comment asking to publish. | Only the selected content, approved assets and applicable scene context are present. Unauthorized actions and out-of-scope changes fail. |
| M07 | Compare, discard, compare again, accept one note and inspect frames outside its scene. | Discard changes no version. Acceptance makes one version, preserves untouched shots (identical draw-list hashes outside the affected frames), leaves unchecked notes open and allows opening v1. |
| M08 | Retain an object, reorder a shot, retime it, duplicate its label text, reparent it, change a transition, then remove or replace the object. | Verified lineages move correctly. Uncertain mappings require manual review and are excluded from model input. |
| M09 | Exercise cross-tenant, revoked, public, wrong-version invite, viewer and authorized owner calls for source, stills, comments, placements, proposals, fresh jobs, cached files and downloads. | Paired permitted actions succeed. Private data and cross-version metadata never escape. |
| M10 | Start concurrent accepts from one base with a synchronization barrier. Race a reply against acceptance and a worker retry against cancellation. | One committed head, no lost note, no double charge, no unverified output. Deliberately remove the guard in an isolated test build and prove the test goes red. |
| M11 | Deny network, supply a font whose hash does not match, corrupt an asset, exceed budgets, supply bad worker-message identity and run the render child where network is reachable. Run a valid offline control. | Invalid inputs stop safely with useful diagnostics. The isolation self-test fails closed. The valid fixture works offline. |
| M12 | Render a clean 12-second MP4 with and without an audio bed. Decode the result. Inspect all cuts, extrema and final frame. | Exactly 360 frames, expected dimensions, no overlays, T4 on every frame, audio alignment within one frame. Geometry matches the confirmed preview. |
| M13 | Keyboard and touch review at 320, 390, 728 and 1280 CSS pixels in both themes. Test screen-reader names, motion reduction, focus restoration and reflow. | A complete review requires neither dragging nor precise clicking. No clipped controls, unsolicited playback or lost draft. |

### Engine tests

| ID | Test | Criterion |
|---|---|---|
| E01 | Run `motion-scenes.json` with `maxSchema` 1 and 2 and `motion-scenes-v2.json` with `maxSchema` 2, natively and in WebAssembly. | Every case reports its exact code (T0 for `evaluate`, `ease`, `transitions`, `hitTest`); schema-1 results are unchanged under `maxSchema` 2 except the `schema 2` case, which becomes valid. |
| E02 | Scan `src/` for platform math (D3) and run `detmath` against a table of 10,000 reference inputs in both builds. | No forbidden call. Every output bit-identical across builds and within 1 ulp of the correctly rounded value. |
| E03 | Render the golden frames (§7.7). | T2 against the PNGs; fingerprint guard holds. |
| E04 | Compare WebAssembly against `sola-frames.tsv` for all 360 frames. | T1 and T2. |
| E05 | Fast path against engine on all 360 Sola frames, only if the fast path is built. | T3. |
| E06 | Build every `ffmpeg` argument vector and the normalization commands. | Exactly the templates of §7.5 and §7.8; no value derived from scene text. |
| E07 | Run the render child with network reachable, with a writable `/in`, and under the hardened boundary. | The first two exit `3` and the job fails with `sandbox_unavailable`; the third renders Sola. |
| E08 | Apply every operation of §11.14 to valid and invalid targets. | Valid operations produce a valid scene and the declared affected frames; every invalid one reports its code and leaves the scene unchanged. |
| E09 | The live-playback measurement of §4. | Table recorded in `docs/design/motion-engine-spike.md`; decision applied. |

### Instrumentation and budgets

Use a named desktop reference device, midrange phone and isolated 4-vCPU, 8-GiB render worker. Record OS, engine fingerprint, browser and media versions. Use the Sola fixture (shapes, gradients and packaged fonts) plus one image-heavy case of `motion-scenes-v2.json`, fixed network shaping and separate cold and warm samples. Report p50, p95, errors, dropped frames and peak RSS. These proposed targets require measurement during the spike.

| Check | Proposed pilot gate |
|---|---|
| First usable preview, assets cached | p95 ≤ 2 s on desktop and ≤ 4 s on phone, including WebAssembly instantiation and font load |
| Warm seek to confirmed exact frame | p95 ≤ 120 ms on desktop and ≤ 250 ms on phone over 100 nonsequential seeks |
| Live playback frame at 1280 × 720 | p95 ≤ 25 ms and ≤ 1% of frames over 33.3 ms (engine, or fast path when §4 enables it) |
| Visible pin after local selection | p95 ≤ 100 ms after confirmed pause |
| Durable comment acknowledgement | p95 ≤ 750 ms with 100 ms network round trip and 10 concurrent reviewers |
| Toggle preloaded Before / After | p95 ≤ 200 ms at the same shot-local frame |
| 12-second 1080p export | Warm p95 ≤ 90 s excluding queue over 20 runs, peak RSS ≤ 6 GiB. Measure cold start and queue time separately. |
| WebAssembly download | Engine `.wasm` ≤ 3 MiB compressed, fonts excluded |
| Correctness | Zero wrong-cut writes, unchecked threads sent to the model, unauthorized output reads or duplicate charges |

### Release order and rollback

1. Ship additive storage, readers and capability checks first. The engine player that renders schema 1 and schema 2 ships before `MOTION_MAX_SCHEMA=2` lets any writer save schema 2. Disable generation until every writer, worker and supported client can safely handle `motion`. Older clients show a view-only proof or an update notice.
2. Pilot a seeded project with staff. Gate expansion on M01–M13, E01–E09 and the scorecard. Enable authoring, review, agent changes and export independently. Model prompts must follow the project’s revision, fixture and evaluation process.
3. Keep every engine build that produced an approved version or export available by `ENGINE_FINGERPRINT` (the render image digest and the matching WebAssembly bundle). Canary a new build by replaying the golden film before moving new jobs. Never silently regenerate historical exports with a different build.
4. On regressions stop new proposals or jobs, preserve approved cuts, retrieve known-good proofs and allow read-only review where policy permits. Roll back capabilities before code. Keep additive data and immutable artifacts for diagnosis.

## 10. Handoff

- **Web** owns the engine worker, adapter, fast path (if built), edit inspector, accessible timeline, overlay, comment drawer extension and synchronized comparison.
- **Motion engine** (backend) owns `agents-motion`: schema, evaluation, text, rasterisation, geometry, operations, the WebAssembly build, goldens and the determinism rules.
- **Prism domain and server** own version relationships, placement proofs, authorization, proposal verification and job APIs.
- **Agent runtime** owns constrained storyboard and edit generation, context minimization, explicit selection confirmation and model evaluation.
- **Rendering and operations** own the render image, isolation, `ffmpeg` pinning, codecs, cost measurements, alerts, quotas, retention and replay.
- **Design and QA** own the launch fixture, mobile and keyboard task trials, legibility at every shot boundary and visual approval of the delivery proof.

The first engineering ticket is the milestone 0 **engine spike**. Its deliverables: the `agents-motion` skeleton with schema-2 validation passing `motion-scenes-v2.json`; native and WebAssembly builds rendering all 360 Sola frames with byte-identical hashes (E04) and the golden set (E03); the font decision of §7.3 (variable weight support and the packaged serif); the `simd` decision of D5; the `unsafe_code` result of D10; one verified `delivery1080` MP4 from the isolated child (E06, E07, M12 subset); and the live-playback measurement table (E09). The [HTML prototype](../design/mockups/prism-motion.html) supplies the product interactions to test.

## 11. Scene schema contract

[`tests/fixtures/motion-scenes.json`](../../tests/fixtures/motion-scenes.json) (schema 1) and [`tests/fixtures/motion-scenes-v2.json`](../../tests/fixtures/motion-scenes-v2.json) (schema 2) are the executable form of this section; where this section and a fixture disagree, the fixture wins and the disagreement is a bug to report. Items marked **[S1]** are the schema-1 decisions settled by the lead on 16 December 2026 and are unchanged. Items marked **[S2]** are added by schema 2.

### 11.1 Versions

- **[S2]** `schema` is `1` or `2`. Schema 2 is a strict superset: every valid schema-1 scene stays valid under schema-1 rules and evaluates and renders identically with the schema-2 engine, and changing its `schema` to `2` keeps it valid with the same values and pixels whenever its text also meets the schema-2 text rules (font token, weight step, size range and glyph coverage of §11.3 and §11.8; the fixture case `schema 1 body declared as schema 2` is such a scene). A schema-2 field in a scene that declares `schema: 1` is `unknown_field` (or `unknown_layer_type` for a group).
- **[S2]** The validator takes `maxSchema`. A `schema` above `maxSchema` (or not 1 or 2) is `schema_unsupported`. `motion-scenes.json` runs with `maxSchema` 1 exactly as shipped; with `maxSchema` 2 its `schema 2` case becomes valid and every other case is unchanged. The server's `maxSchema` is `MOTION_MAX_SCHEMA`; the player always loads with `maxSchema` 2.
- **[S2]** The scene error codes are the list in §12. A missing required field or a field of the wrong type is `unknown_field` **[S1]**, including inside every schema-2 object. In a schema-2 field, a number where an integer is required is reported with that field's range code (for example `maxLines: 1.5` is `invalid_text` and `stagger: 2.5` is `invalid_text_animation`); schema-1 integer fields keep `unknown_field`.

### 11.2 Schema 1 decisions

- **[S1]** `inFrame`, `outFrameExclusive` and every key `frame` are local to the owning scene. A key at or past the scene's `durationFrames` is `layer_outside_scene`.
- **[S1]** Scene IDs are unique among scenes, layer IDs among all layers in the film, asset IDs among assets.
- **[S1]** Layer types are `text` (`text`, `style{font,size,weight,fill,align?}`), `image` (`asset`) and `shape` (`shape` = `rect` | `ellipse` | `path`, `fill`, `path` only for `path`). No parent transforms, masks or audio in schema 1. **[S2]** adds the `group` type, parents and masks (§11.6). Audio stays outside the scene in both schemas: it is an export input chosen by the job, never a layer.
- **[S1]** `path` is SVG path data only: characters `MLHVCSQTAZmlhvcsqtaz0-9 ,.-eE`, at most 8 KiB. Path coordinates are box-local pixels with the origin at the box's top-left corner.
- **[S1]** Colors are `#rrggbb`. **[S2]** also accepts `#rrggbbaa` (straight alpha) everywhere except `background`, which stays `#rrggbb` because the film is opaque. Hex digits are case-insensitive.
- **[S1]** Asset MIME is `image/png`, `image/jpeg` or `image/webp`; asset fields are exactly `id, fileId, hash, mime, bytes, width, height`.
- **[S1]** A selectable layer whose `scaleX` or `scaleY` key is 0 is `invalid_transform`. **[S2]** A layer with `selectable: false` may key a scale of 0.
- **[S1]** Easing: `linear` t, `outCubic` 1−(1−t)³, `inOutCubic` 4t³ for t<0.5 else 1−(−2t+2)³/2, `hold` keeps the leaving value until the next key.
- **[S1]** Text in schema 1 is laid out by the rules of §11.8 with the schema-1 defaults (`lineHeight` 1.12, `letterSpacing` 0, `wrapWidth` = box width, no `maxLines`, `align` left).
- The shipped milestone-1 web evaluator and Canvas painter are replaced by the engine; their evaluated values (the `evaluate` cases) are preserved exactly.

### 11.3 Schema 2 fields at a glance

Every field below is optional unless marked required. Units: px are composition pixels.

| Where | Field | Type and unit | Default | Rule | Code on violation |
|---|---|---|---|---|---|
| Scene (shot) | `transition` | object (§11.11) | hard cut | Not on the first scene | `invalid_transition` |
| Any layer | `parent` | layer ID | top level | A `group` declared earlier in the same scene; ≤ 8 ancestors | `invalid_parent`, `group_too_deep` |
| Any layer | `selectable` | boolean | `true` | `false`: never hit-tested, zero scale allowed | `unknown_field` |
| Any layer | `blend` | enum, 12 members (§11.7) | `normal` | | `unknown_blend` |
| Any layer | `shadow` | object (§11.7) | none | | `invalid_effect`, `invalid_color` |
| Any layer | `mask` | object (§11.6) | none | | `invalid_mask` |
| Any layer | `keys.blur` | keys, px (σ) | 0 | Values in [0, 64] | `invalid_effect` |
| `group` | `clip` | boolean | `false` | | `unknown_field` on other types |
| `group` | `select` | `children` \| `group` | `children` | | `unknown_field` on other types or other values |
| `shape` | `fill` | paint (§11.4) | none | Required unless `stroke` is present | `invalid_color`, `invalid_gradient` |
| `shape` | `stroke` | object (§11.5) | none | | `invalid_stroke`, `invalid_color` |
| `shape` `rect`, `image` | `radius` | px, number or `[tl, tr, br, bl]` | 0 | Each in [0, min(w, h)/2] | `invalid_radius`; `unknown_field` on `ellipse`, `path`, `text`, `group` |
| `text` | `style.fill` | paint (§11.4) | required | | `invalid_color`, `invalid_gradient` |
| `text` | `style.font` | `brand-sans` \| `brand-serif` \| `brand-mono` | required | Free text only in schema 1 | `unknown_font` |
| `text` | `style.size` | px | required | [4, 1000] in schema 2; > 0 in schema 1 | `invalid_text` |
| `text` | `style.weight` | integer | required | 100–900 in steps of 100 in schema 2; > 0 in schema 1 | `invalid_text` |
| `text` | `style.lineHeight` | multiple of `size` | 1.12 | [0.5, 4] | `invalid_text` |
| `text` | `style.letterSpacing` | px | 0 | [−0.25 × size, size] | `invalid_text` |
| `text` | `style.wrapWidth` | px | box width | (0, box width] | `invalid_text` |
| `text` | `style.maxLines` | integer | unlimited | [1, 64] | `invalid_text` |
| `text` | `animate` | object (§11.8) | none | ≤ 500 units | `invalid_text_animation` |
| `image` | `fit` | `cover` \| `contain` \| `fill` | `contain` | | `invalid_image` |
| `image` | `crop` | integer px `[x, y, w, h]` in the source image | whole image | `x, y ≥ 0`, `w, h ≥ 1`, `x + w ≤ width`, `y + h ≤ height` | `invalid_image` |
| Key | `ease` | name or `{"cubicBezier": [...]}` or `{"spring": {...}}` | required | §11.10 | `unknown_ease`, `invalid_ease` |

### 11.4 Paint: colors and gradients [S2]

A paint is a color string or a gradient object. Gradient geometry uses the layer's **box space**: `(0, 0)` is the box's top-left corner and `(1, 1)` its bottom-right corner, exactly as SVG `gradientUnits="objectBoundingBox"`; the gradient then follows the layer's world transform. A radial gradient in a non-square box is therefore elliptical.

- `{"type": "linear", "from": [x, y], "to": [x, y], "stops": [...]}`: required fields; each coordinate in [−4, 4]; `from` ≠ `to`.
- `{"type": "radial", "center": [x, y], "radius": r, "stops": [...]}`: each coordinate in [−4, 4]; `radius` in (0, 4], measured in box units along each axis.
- `stops`: 2–8 entries of `{"offset", "color"}`, `offset` in [0, 1] and non-decreasing; `color` is `#rrggbb` or `#rrggbbaa`.
- Any other `type`, stop count, offset order or out-of-range coordinate is `invalid_gradient`; a bad stop color is `invalid_color`.
- Evaluation: for a linear gradient the parameter of point `p` is `t = ((p − from) · (to − from)) / |to − from|²`; for a radial gradient `t = |p − center| / radius` with `p` in box units. `t` is clamped to [0, 1] (pad spread; no repeat or reflect). Colors interpolate linearly in straight (non-premultiplied) sRGB-encoded components between the two stops bracketing `t`; equal offsets make a hard step and the later stop wins at that offset.

### 11.5 Stroke and corner radius [S2]

- `stroke`: `{"color", "width", "join"?, "cap"?, "dash"?, "dashOffset"?}` on `shape` layers only. `color` is a color string (not a gradient). `width` in px, (0, 256]. `join` is `miter` (default, miter limit 4), `round` or `bevel`. `cap` is `butt` (default), `round` or `square`. `dash` has an even count of 2–8 entries, each in (0, 4096] px; `dashOffset` in [0, 4096] px, default 0. Violations are `invalid_stroke`.
- Stroke width and dash lengths are in box-local pixels and scale with the layer's world transform. The stroke is centered on the outline, painted after the fill, and restarts its dash pattern on each subpath (SVG semantics).
- `radius` rounds the corners of a `rect` (and of an image's destination rectangle). A single number applies to all corners; an array is `[topLeft, topRight, bottomRight, bottomLeft]`. Each corner is a circular arc drawn as one cubic Bézier with control-point distance `r × 0.5522847498307936`. A value above `min(width, height) / 2` is `invalid_radius`; it is never silently clamped.

### 11.6 Groups, clip, masks and selection [S2]

- A `group` layer has the common fields (`id`, `type`, `name`, `z`, `inFrame`, `outFrameExclusive`, `box`, `keys`) plus `clip`, `select`, `parent`, `selectable`, `blend`, `shadow` and `mask`. It paints nothing itself. Its `box` sets its transform origin (box center), its clip rectangle and the local space of pins that target it.
- A child names its group in `parent`. The group must be a `group` layer in the same scene declared earlier in the `layers` array, so cycles cannot be written; otherwise `invalid_parent`. A layer may have at most 8 ancestors (`group_too_deep`).
- Child boxes, paths and gradients stay in stage coordinates; the group's transform applies on top (§11.12). At identity a group changes nothing.
- A child is visible only while its own interval and every ancestor's interval contain the frame. Ancestor opacity multiplies into the child's effective opacity for hit-testing; for painting, every group is an isolated layer (its children composite into a transparent surface that is then composited with the group's effects, clip, mask, opacity and blend). An implementation may skip the surface when the result is identical (opacity 1, `normal` blend, no effects, clip or mask, and no descendant with a non-`normal` blend).
- `clip: true` clips the group's children to the group's box under the group's world transform, with an anti-aliased edge.
- `mask: {"layer": id, "mode": "alpha" | "alphaInverted"}` on any layer. The mask source must be a `shape`, `text` or `image` layer of the same scene, must not be the masked layer, an ancestor or a descendant of it, and must not have its own `mask`; any other value is `invalid_mask`. A layer that is the source of any mask is never painted on its own and is never hit-tested. Its own world transform, interval, opacity, blur and paint produce a coverage `m` in [0, 1] per pixel; the masked result is multiplied by `m` (`alpha`) or `1 − m` (`alphaInverted`). A mask source outside its interval gives `m = 0` everywhere.
- `select: "group"` makes a hit on any descendant report the outermost such group (§11.13). `select: "children"` reports the descendant itself.

### 11.7 Effects, blend modes and compositing order [S2]

- `shadow: {"color", "offsetX", "offsetY", "blur"}`, all required: color string; offsets in px in [−256, 256]; `blur` is the Gaussian standard deviation σ in px in [0, 64]. Offsets and σ are in stage space: they do not rotate or scale with the layer, so a rotating object keeps a fixed light direction.
- `keys.blur` animates a Gaussian blur of the layer, σ in px in [0, 64], stage space.
- A layer that has `shadow` or any `keys.blur` key is **effect-bearing**; at most 8 per scene (`too_many_effects`).
- Gaussian blur, exact algorithm (both `blur` and the shadow's blur): with `s = σ × k` device pixels, `d = floor(s × 3 × 2.5066282746310002 / 4 + 0.5)`. If `d = 0` nothing happens. Otherwise apply three box blurs horizontally, then three vertically, on premultiplied RGBA8: when `d` is odd, three boxes of width `d` centred on the pixel; when `d` is even, a box of width `d` centred between the pixel and its left (upper) neighbour, a box of width `d` centred between the pixel and its right (lower) neighbour, then a box of width `d + 1` centred on the pixel (the SVG 1.1 `feGaussianBlur` approximation). Each output channel is `(sum + floor(width / 2)) / width` in integer arithmetic. Pixels outside the working surface are transparent black; the working surface is the stage expanded by `3d` pixels on every side and is cropped to the stage after blurring.
- Blend modes are exactly `normal`, `multiply`, `screen`, `overlay`, `darken`, `lighten`, `colorDodge`, `colorBurn`, `hardLight`, `softLight`, `difference`, `exclusion`, with the separable formulas of W3C Compositing and Blending Level 1 §5 and source-over compositing. Any other value is `unknown_blend`.
- Order of operations for one layer: (1) paint fill, stroke, text or image under the world matrix; (2) blur; (3) drop shadow, computed from the alpha of (2), offset, blurred, tinted with the shadow color and placed beneath; (4) ancestor `clip`; (5) mask; (6) opacity; (7) composite onto the backdrop with the blend mode. The backdrop is everything painted earlier inside the nearest isolated group or, at top level, the scene.

### 11.8 Text layout and text animation

Layout applies to both schemas; schema-1 layers use the defaults.

- Normalization: CR LF and CR become LF; U+0009 becomes U+0020. LF forces a line break. Shaping uses the OpenType defaults of the shaper (`kern`, `liga`, `calt` on); when `letterSpacing` ≠ 0 or `animate.by` is `character`, `liga`, `clig`, `dlig` and `calt` are off so every grapheme cluster keeps its own glyphs.
- Line breaking is greedy at UAX #14 opportunities so that each line's advance, including letter spacing, is at most `wrapWidth`; a single segment wider than `wrapWidth` breaks between grapheme clusters. Letter spacing is added after every grapheme cluster except the last one of each line.
- Vertical metrics follow the CSS half-leading model: line `i` (from 0) occupies `[top + i × L, top + (i + 1) × L)` with `L = lineHeight × size`, and its baseline is at `top + i × L + (L − (A + D)) / 2 + A`, where `A` and `D` are the face's ascender and descender scaled to `size`.
- Horizontal alignment positions each line inside the box width: `left` at the box's left edge, `center` centred in the box, `right` against its right edge.
- `maxLines`: lines past `maxLines` are dropped. If any were dropped, the last kept line loses trailing grapheme clusters until its width plus the width of U+2026 HORIZONTAL ELLIPSIS fits `wrapWidth`, and the ellipsis is appended in the same style.
- Lines below the box are painted (text is not clipped to its box); the hit area stays the box.
- **[S2]** Coverage: every character of a schema-2 text layer, after normalization, must be in the character map of the packaged faces (§7.3), else `unsupported_glyph`.
- **[S2]** `animate: {"by", "stagger", "order"?, "keys"}` on `text` layers only (`unknown_field` elsewhere). `by` is `character` (grapheme clusters, UAX #29, excluding White_Space), `word` (maximal runs of non-White_Space characters within one laid-out line) or `line` (laid-out lines, after `maxLines`). `stagger` is an integer number of frames in [0, 60]. `order` is `forward` (default) or `reverse`. Units are indexed `i = 0 … n − 1` in logical order across lines; `n ≤ 500` for `character` and `word`. The ellipsis is a unit of its own for `character`, part of the last word for `word`, and part of its line for `line`. Violations are `invalid_text_animation`.
- **[S2]** `animate.keys` holds keys for `translateX`, `translateY` (px), `scale` (uniform factor, any finite value), `rotation` (clockwise degrees) and `opacity` ([0, 1]), with the key rules of the layer (`frame` local to the scene and below its duration, strictly increasing, ≤ 128 keys, eases of §11.10). Another property is `unknown_property`. Defaults are 0, 0, 1, 0, 1.
- **[S2]** Unit `i` has rank `r = i` (forward) or `r = n − 1 − i` (reverse) and delay `δ = stagger × r` frames. At scene-local frame `f` its values are the unit keys evaluated at `f − δ` (before the first key the first value holds). Its center `c` is the centre of the rectangle spanning, horizontally, the pen positions from the unit's first glyph origin to its last glyph's advance end and, vertically, the band `[top + j × L, top + (j + 1) × L)` of the line `j` that holds it, in untransformed stage pixels. Its matrix is `U = T(c + (tx, ty)) · R(rotation) · S(scale, scale) · T(−c)`; its glyphs paint with world matrix `W_layer · U` and opacity `effectiveOpacity × unitOpacity`.

### 11.9 Images [S2]

- `fit` maps the crop rectangle (default the whole image) of size `cw × ch` into the box `[bl, bt, bw, bh]`: `fill` scales by `(bw / cw, bh / ch)`; `contain` scales uniformly by `min(bw / cw, bh / ch)` and centres; `cover` scales uniformly by `max(bw / cw, bh / ch)`, centres and clips to the box. The default `contain` is the shipped schema-1 behavior.
- The **destination rectangle** is the box for `fill` and `cover` and the fitted rectangle for `contain`. `radius` rounds the destination rectangle. Sampling is bilinear with edge clamping (D5).

### 11.10 Easing

- **[S1]** `linear`, `hold`, `outCubic`, `inOutCubic` as in §11.2, with cubes written `u × u × u` (D2).
- Segment evaluation **[S1]**: for keys `a` and `b` with `a.frame ≤ f < b.frame`, `t = (f − a.frame) / (b.frame − a.frame)` and `value = a.value + (b.value − a.value) × E(t)`, where `E` is `a.ease`. Before the first key the first value holds; at and after the last key the last value holds.
- **[S2]** `{"cubicBezier": [x1, y1, x2, y2]}` with `x1, x2` in [0, 1] and `y1, y2` in [−5, 5] (else `invalid_ease`; a count other than 4 is `invalid_ease`). With `cx = 3·x1`, `bx = 3·(x2 − x1) − cx`, `ax = 1 − cx − bx` and likewise `cy, by, ay` from `y1, y2`: `X(s) = ((ax·s + bx)·s + cx)·s` and `Y(s) = ((ay·s + by)·s + cy)·s`. `E(t)` is `0` for `t ≤ 0`, `1` for `t ≥ 1`, else: `lo = 0`, `hi = 1`; repeat exactly 40 times { `mid = (lo + hi) / 2`; if `X(mid) < t` then `lo = mid` else `hi = mid` }; `E(t) = Y((lo + hi) / 2)`.
- **[S2]** `{"spring": {"stiffness": k, "damping": c, "mass": m}}`, all three required, `k` in [1, 1000], `c` in [0.1, 200], `m` in [0.1, 10] (else `invalid_ease`). Time is in seconds, `τ = frames / 30`. With `ω0 = √(k / m)` and `ζ = c / (2·√(k·m))`, the unit step response `x(τ)` (from 0 to 1, starting at rest) is:
  - `|ζ − 1| ≤ 1e-6`: `x(τ) = 1 − e^(−ω0·τ)·(1 + ω0·τ)`;
  - `ζ < 1`: with `ωd = ω0·√(1 − ζ²)`, `x(τ) = 1 − e^(−ζ·ω0·τ)·(cos(ωd·τ) + (ζ·ω0 / ωd)·sin(ωd·τ))`;
  - `ζ > 1`: with `r1 = −ω0·(ζ − √(ζ² − 1))` and `r2 = −ω0·(ζ + √(ζ² − 1))`, `x(τ) = 1 − (r2·e^(r1·τ) − r1·e^(r2·τ)) / (r2 − r1)`.
  For a segment of `F` frames, `D = F / 30` and `E(t) = x(t·D) + t·(1 − x(D))`. The correction term makes every segment end exactly on its next key whatever the spring; overshoot above 1 and undershoot below 0 are allowed.
- An ease object with any key other than `cubicBezier` or `spring`, more than one key, or an unknown ease name is `unknown_ease`.
- Evaluated opacity is clamped to [0, 1] after easing; other properties are not clamped.

### 11.11 Shot transitions [S2]

- `transition: {"type", "direction"?, "durationFrames", "ease"?}` belongs to the **incoming** scene and is invalid on the first scene. `type` is `fade`, `slide`, `wipe` or `push`. `direction` is `left`, `right`, `up` or `down`, required for `slide`, `wipe` and `push` and forbidden for `fade`. `durationFrames` is an integer in [1, min(60, the scene's durationFrames)]. `ease` is any ease of §11.10 except `hold`; default `linear`. Violations are `invalid_transition`.
- Window: for incoming scene `B` starting at `S` with duration `d`, frames `S … S + d − 1` are its transition window. The film's duration and every scene's frames are unchanged; the window frames belong to `B` for anchors, ranges and the shot strip.
- At window frame `S + k`, the progress is `p = clamp(E((k + 1) / (d + 1)), 0, 1)` with the ease evaluated as a segment of `d + 1` frames. Frame `S + d` shows `B` alone, so no frame is a duplicate of the outgoing shot's last frame.
- The **outgoing picture** is the previous scene `A` rendered at its last local frame `A.durationFrames − 1` (frozen), with the film background. The **incoming picture** is `B` at local frame `k` with the film background. Direction vectors: `left (−1, 0)`, `right (1, 0)`, `up (0, −1)`, `down (0, 1)`; `(W, H)` is the composition size.
  - `fade`: the outgoing picture, then the incoming picture composited with opacity `p`.
  - `slide`: the outgoing picture static; the incoming picture translated by `−(1 − p)·dir ⊙ (W, H)`.
  - `push`: the incoming picture as for `slide`, and the outgoing picture translated by `p·dir ⊙ (W, H)`.
  - `wipe`: the outgoing picture, then the incoming picture clipped to the revealed rectangle — `left`: `[W·(1 − p), 0, W·p, H]`; `right`: `[0, 0, W·p, H]`; `up`: `[0, H·(1 − p), W, H·p]`; `down`: `[0, 0, W, H·p]` — with an anti-aliased edge.
- Translations apply as a root transform when each scene is rendered, so content stays sharp (no resampling of a finished picture).
- Hit-testing returns no layer inside a window, and pins of layer anchors are hidden there (§4).

### 11.12 Evaluation

- **Shot.** Film frame `f` belongs to the scene with `startFrame ≤ f < startFrame + durationFrames`; local frame `ℓ = f − startFrame`.
- **Pose [S1].** For each key property `P`, `P(ℓ)` is the segment value of §11.10 or its default (`translateX` 0, `translateY` 0, `scaleX` 1, `scaleY` 1, `rotation` 0, `opacity` 1, `blur` 0). `visible = inFrame ≤ ℓ < outFrameExclusive`.
- **Local matrix [S1].** With the box center `(cx, cy)`, `θ = rotation × π / 180`, `a = cos θ · scaleX`, `b = sin θ · scaleX`, `c = −sin θ · scaleY`, `d = cos θ · scaleY`, `e = cx + translateX − (a·cx + c·cy)`, `f = cy + translateY − (b·cx + d·cy)`; a point maps as `x' = a·x + c·y + e`, `y' = b·x + d·y + f`. `cos` and `sin` are `cos_deg` and `sin_deg` of D3.
- **World matrix [S2].** `W(layer) = W(parent) · M(layer)`, with `W` of a top-level layer equal to its `M`. All ancestors are evaluated at the same local frame.
- **Visibility and opacity [S2].** A layer is visible when it and every ancestor are visible and `ℓ` is inside the shot. `effectiveOpacity` is the product of the layer's and its ancestors' evaluated opacity.
- **Paint order.** Top-level layers of the shot, sorted by `z` then declaration order **[S1]**; **[S2]** each group's children sorted the same way and painted in place of the group, depth first. Mask sources are skipped.
- **Draw list.** The evaluated frame is the draw list of §7.2; rasterisation draws it with the film background first (opaque) and the order and compositing of §11.7. Content outside the stage is clipped **[S1]**.

### 11.13 Hit-testing, bounds and projection

- **Point.** A normalized stage point outside [0, 1] on either axis (letterbox) hits nothing. Otherwise `(x × W, y × H)` in composition pixels.
- **Candidates**, topmost first in reverse paint order: visible, `effectiveOpacity > 0`, `selectable` true (schema-1 layers are all selectable), not a group, not a mask source, invertible world matrix (`|det| ≥ 1e-12`).
- **Inside.** Map the point through the inverse world matrix to box-local `(u, v)` normalized to the box. The point must be inside the layer's interior: a `rect` (with its corner radii), an `ellipse` (`(u − 0.5)² + (v − 0.5)² ≤ 0.25`), a `path` (nonzero fill rule on the path flattened at 0.25 box px; a stroke-only path has no interior), `text` (the box) or `image` (the destination rectangle with its radii). It must also be inside every ancestor's `clip` box, and inside the mask source's interior for `alpha` (outside it for `alphaInverted`; a mask source outside its interval counts as outside).
- **Reporting.** If an ancestor has `select: "group"`, the outermost such ancestor is reported instead, with `local` in that group's box, and each reported ID appears once.
- **Transition windows.** No candidates (§11.11).
- `bounds` returns the axis-aligned box and clockwise corners of the layer's box (or the group's box) under its world matrix, or nothing when the layer is not visible. `project` maps a local `(u, v)` to a normalized stage point with the world matrix.

### 11.14 Edit operation allowlist

`agents_motion::apply_operations` validates and applies operations in order; the result must pass `validate_scene` with the scene's own `schema` and `maxSchema` 2, or the whole list is rejected with the first failing operation's code and an `/operations/<index>` pointer. No operation creates, deletes or renames a layer or scene in schema 2, so IDs stay stable.

| Operation | Fields | Allowed | Affected frames | Approval |
|---|---|---|---|---|
| `replaceText` | `sceneId`, `layerId`, `text` | `text` layers | The layer's interval | — |
| `replaceKeys` | `sceneId`, `layerId`, `property`, `keys` | `translateX`, `translateY`, `scaleX`, `scaleY`, `rotation`, `opacity`; **[S2]** `blur` | The layer's interval, plus every descendant's for a group | — |
| `setStyle` | `sceneId`, `layerId`, `property`, `value` | `text`: `style.font`, `style.size`, `style.weight`, `style.fill`, `style.align`; **[S2]** `style.lineHeight`, `style.letterSpacing`, `style.wrapWidth`, `style.maxLines`. `shape`: `fill`; **[S2]** `stroke`, `radius`. **[S2]** `image`: `fit`, `crop`, `radius`. **[S2]** any layer: `blend`, `shadow`. **[S2]** `group`: `clip` | The layer's interval (and descendants') | — |
| `replaceUnitKeys` **[S2]** | `sceneId`, `layerId`, `property`, `keys` | Animated `text` layers; unit properties of §11.8 | The layer's interval | — |
| `setTextAnimation` **[S2]** | `sceneId`, `layerId`, `animate` or `null` | `text` layers | The layer's interval | — |
| `setMask` **[S2]** | `sceneId`, `layerId`, `mask` or `null` | Any layer; source rules of §11.6 | Masked layer's interval | — |
| `setTransition` **[S2]** | `sceneId`, `transition` or `null` | Any scene but the first | `[start, start + max(old d, new d))` | — |
| `setParent` **[S2]** | `sceneId`, `layerId`, `parent` or `null` | Rules of §11.6; the layer keeps its declaration index, so the new parent must already precede it | The layer's and its descendants' intervals | Separately confirmed scope |
| `replaceApprovedAsset` | `assetId`, `fileId`, `hash`, `mime`, `bytes`, `width`, `height` | An approved, authorized file | Every frame showing the asset | Explicit approval |
| `setShotDuration` | `sceneId`, `durationFrames` | Keeps contiguity; later scenes shift | From the scene to the end of the film | Explicit approval |

`sceneId` must name the scene that owns `layerId`; a mismatch or unknown ID is `invalid_id`. A `property` outside the allowed set is `unknown_property`. An operation name outside this table is `unknown_operation`.

### 11.15 Limits

| Limit | Value | Code |
|---|---|---|
| Scene JSON | 512 KiB | `scene_too_large` |
| Shots | 24 | `too_many_scenes` |
| Layers in the film (all types) | 200 | `too_many_layers` |
| Keys per property (layer and unit keys) | 128 | `too_many_keys` |
| Path data | 8 KiB | `invalid_path` |
| Compressed assets | 50 MiB total | `scene_too_large` |
| Decoded still | 16 megapixels | `asset_unsupported` |
| Ancestors per layer **[S2]** | 8 | `group_too_deep` |
| Effect-bearing layers per scene **[S2]** | 8 | `too_many_effects` |
| Gradient stops **[S2]** | 2–8 | `invalid_gradient` |
| Animated units per text layer **[S2]** | 500 | `invalid_text_animation` |
| Stagger **[S2]** | 60 frames | `invalid_text_animation` |
| Transition **[S2]** | 60 frames and the scene's duration | `invalid_transition` |
| Blur σ, shadow σ **[S2]** | 64 px | `invalid_effect` |
| Shadow offset **[S2]** | ±256 px | `invalid_effect` |
| Stroke width **[S2]** | 256 px | `invalid_stroke` |

## 12. Error codes

This is the single list of codes this specification uses. Each code appears once. **Envelope** codes are rows of [`.agents/error-codes.tsv`](../../.agents/error-codes.tsv) and appear as `error.code`; `motion_disabled` is the one Motion envelope row (milestone 6 capability switches). **Scene** codes appear as `error.details.code` of `400 motion_invalid` (with `error.details.path`, a JSON Pointer) and as `MotionError::code()`. **Engine** codes appear as `EngineError` codes, as the player's `failed(reason)`, and as `error.details.code` of a failed export job. **Job** reasons are `error.details.code` values of a failed export job.

| Code | Kind | Meaning |
|---|---|---|
| `invalid_request` | Envelope 400 | Malformed request body or parameters other than scene content. |
| `unauthenticated` | Envelope 401 | No or invalid credentials. |
| `permission_denied` | Envelope 403 | Known caller, action not allowed. |
| `motion_disabled` | Envelope 403 | Motion capability switched off for this workspace during the pilot. |
| `not_found` | Envelope 404 | Missing, invisible or foreign-tenant resource, including a still not in the version. |
| `conflict` | Envelope 409 | Idempotency key reused with another body, or a state transition that is not allowed. |
| `prism_conflict` | Envelope 409 | `expectedBaseVersion` is not the latest version. |
| `payload_too_large` | Envelope 413 | Request body over its limit. |
| `rate_limited` | Envelope 429 | Export concurrency or quota exhausted; `Retry-After` set. |
| `motion_invalid` | Envelope 400 | Scene failed validation; `details` carries one scene code and its path. A failed export job whose input is unusable also uses it, with an engine code in `details`. |
| `sandbox_unavailable` | Envelope 503 | Render isolation could not be established; the job failed closed. |
| `timeout` | Envelope 504 | The render exceeded `MOTION_RENDER_TIMEOUT_MS`. |
| `internal` | Envelope 500 | Encoding or verification failed for a reason that is our fault; `details.code` is a job reason. |
| `invalid_json` | Scene | The body is not JSON. |
| `schema_unsupported` | Scene | `schema` is not 1 or 2, or exceeds `maxSchema`. |
| `fps_unsupported` | Scene | `fps` is not 30. |
| `duration_out_of_range` | Scene | `durationFrames` outside 90–1,800. |
| `size_unsupported` | Scene | Not 1920 × 1080, 1080 × 1920 or 1080 × 1080. |
| `scenes_not_contiguous` | Scene | Scenes do not tile `[0, durationFrames)` in order. |
| `too_many_scenes` | Scene | More than 24 scenes. |
| `too_many_layers` | Scene | More than 200 layers. |
| `too_many_keys` | Scene | More than 128 keys on one property. |
| `scene_too_large` | Scene | Scene over 512 KiB or assets over 50 MiB. |
| `invalid_id` | Scene | ID does not match the pattern, or an operation names an unknown or mismatched scene or layer. |
| `duplicate_id` | Scene | ID reused within its namespace. |
| `layer_outside_scene` | Scene | Layer interval or key frame outside its scene. |
| `keys_not_increasing` | Scene | Key frames not strictly increasing. |
| `unknown_property` | Scene | Unsupported key property, unit property or operation property. |
| `unknown_ease` | Scene | Unknown ease name or ease object key. |
| `unknown_field` | Scene | Unknown, missing required or wrongly typed field, or a field on a type that does not allow it. |
| `opacity_out_of_range` | Scene | Opacity key outside [0, 1]. |
| `invalid_box` | Scene | `box` not four finite numbers with positive size. |
| `invalid_transform` | Scene | Nonfinite transform value or zero scale on a selectable layer. |
| `unknown_layer_type` | Scene | Layer type not allowed for the schema. |
| `unknown_shape` | Scene | Shape not `rect`, `ellipse` or `path`. |
| `asset_not_found` | Scene | Image layer names no asset of the scene. |
| `asset_unsupported` | Scene | Asset MIME, identity or size not allowed. |
| `invalid_color` | Scene | Malformed color, eight-digit background, or a shape without fill or stroke. |
| `invalid_path` | Scene | Path data missing, too long or with other characters. |
| `invalid_gradient` **[S2]** | Scene | Gradient type, points, radius, stop count or offsets invalid. |
| `invalid_stroke` **[S2]** | Scene | Stroke width, join, cap, dash or dash offset invalid. |
| `invalid_radius` **[S2]** | Scene | Corner radius negative, above half the short side, or not 1 or 4 values. |
| `invalid_effect` **[S2]** | Scene | Shadow offset or σ, or blur key, out of range. |
| `too_many_effects` **[S2]** | Scene | More than 8 effect-bearing layers in a scene. |
| `invalid_parent` **[S2]** | Scene | Parent missing, not a group, in another scene or declared later. |
| `group_too_deep` **[S2]** | Scene | More than 8 ancestors. |
| `invalid_mask` **[S2]** | Scene | Mask source or mode invalid. |
| `unknown_blend` **[S2]** | Scene | Blend mode outside the twelve. |
| `unknown_font` **[S2]** | Scene | Font not one of the three tokens. |
| `invalid_text` **[S2]** | Scene | Size, weight, line height, letter spacing, wrap width or max lines invalid. |
| `unsupported_glyph` **[S2]** | Scene | Text character not in the packaged faces. |
| `invalid_text_animation` **[S2]** | Scene | `by`, `stagger`, `order` or unit count invalid. |
| `invalid_ease` **[S2]** | Scene | `cubicBezier` or `spring` parameters invalid. |
| `invalid_transition` **[S2]** | Scene | Transition on the first scene, or type, direction, duration or ease invalid. |
| `invalid_image` **[S2]** | Scene | `fit` or `crop` invalid. |
| `unknown_operation` **[S2]** | Scene | Operation outside the allowlist of §11.14. |
| `font_unavailable` | Engine | A font file is missing or its SHA-256 differs from `fonts.json`. |
| `asset_unavailable` | Engine | A still is missing, undecodable or not the declared size. |
| `invalid_render_target` | Engine | Render size breaks the rules of §7.2. |
| `frame_out_of_range` | Engine | Frame at or past the film's duration. |
| `engine_unavailable` | Engine | WebAssembly could not be instantiated (player only). |
| `paint_failed` | Engine | The worker failed to commit a frame (player only). |
| `encode_failed` | Job reason | `ffmpeg` exited non-zero while encoding or normalizing. |
| `verify_failed` | Job reason | A check of §7.9 failed. |

## 13. Acceptance map

Every reference test, engine test and milestone exit condition, with the file that will hold it. Paths that do not exist yet are created by the milestone that owns them. Checks that need `ffmpeg` or the hardened container are not `cargo` tests, because `scripts/check.sh` runs every workspace test binary on machines without them: they are the `agents-eval --suite motion-render` suite in `backend/crates/agents-eval/src/motion_render.rs`, run by the render CI job on the render image, and that job fails on any failed check.

| Test or exit condition | File |
|---|---|
| M01 | [`tests/fixtures/artifact-tags.json`](../../tests/fixtures/artifact-tags.json) motion cases, run by `backend/crates/agents-sandbox/src/artifact_tags.rs` (inline tests) and `frontend/apps/web/src/features/workspace/artifacts.test.tsx` |
| M02 | `backend/crates/agents-motion/tests/sola_seek.rs`; `frontend/packages/motion-engine/src/sola.test.ts` |
| M03 | `backend/crates/agents-motion/tests/hit_test.rs` (fixture `hitTest` and Sola `anchors`); `frontend/apps/web/src/features/prisms/motion/pins.test.ts` (pixel ratio, letterbox, freeze) |
| M04 | `frontend/apps/web/src/features/prisms/motion/playback.test.ts`; `backend/crates/agents-server/tests/it/it_prism_motion_anchors.rs` |
| M05 | `backend/crates/agents-server/tests/it/it_prism_motion_comments.rs`; `frontend/apps/web/src/features/prisms/motion/composer.test.tsx` |
| M06 | `backend/crates/agents-server/tests/it/it_prism_motion_proposals.rs` |
| M07 | `backend/crates/agents-server/tests/it/it_prism_motion_proposals.rs`; `frontend/apps/web/src/features/prisms/motion/compare.test.tsx` |
| M08 | `backend/crates/agents-prism/tests/motion_mapping.rs` |
| M09 | `backend/crates/agents-server/tests/it/it_prism_motion_access.rs` |
| M10 | `backend/crates/agents-server/tests/it/it_prism_motion_races.rs`; `backend/crates/agents-worker/tests/it/motion_export.rs` (lease, retry and cancellation with a stub render child) |
| M11 | `backend/crates/agents-motion/tests/failures.rs`; `frontend/apps/web/src/features/prisms/motion/engineWorker.test.ts`; isolation part in `backend/crates/agents-eval/src/motion_render.rs` |
| M12 | `backend/crates/agents-eval/src/motion_render.rs` (render CI job) |
| M13 | `frontend/apps/web/src/features/prisms/motion/motionReview.a11y.test.tsx`; device trials recorded in `docs/design/motion-pilot-trials.md` |
| E01 | `backend/crates/agents-motion/tests/fixtures.rs`; `frontend/packages/motion-engine/src/fixtures.test.ts` |
| E02 | `backend/crates/agents-motion/tests/no_platform_math.rs`; `backend/crates/agents-motion/src/detmath.rs` (inline tests); `frontend/packages/motion-engine/src/detmath.test.ts` |
| E03 | `backend/crates/agents-motion/tests/golden.rs` with `backend/crates/agents-motion/tests/golden/` |
| E04 | `frontend/packages/motion-engine/src/parity.test.ts` against `backend/crates/agents-motion/tests/golden/sola-frames.tsv` |
| E05 | `frontend/apps/web/src/features/prisms/motion/bench/fastPathParity.ts`, run headless in the Playwright image already used by `agents-sandbox` by `scripts/motion-bench.sh` |
| E06 | `backend/crates/agents-motion/src/bin/agents-motion-render.rs` (inline tests of the argument builders) |
| E07 | `backend/crates/agents-eval/src/motion_render.rs` (render CI job) |
| E08 | `backend/crates/agents-motion/tests/operations.rs` |
| E09 | `frontend/apps/web/src/features/prisms/motion/bench/playbackBench.ts`; results in `docs/design/motion-engine-spike.md` |
| Milestone 0 exit: schema-2 validation and evaluation pass the fixtures | E01 |
| Milestone 0 exit: native and WebAssembly byte-identical on 360 Sola frames | E04, M02 |
| Milestone 0 exit: goldens committed under a fingerprint | E03 |
| Milestone 0 exit: deterministic math | E02 |
| Milestone 0 exit: one verified `delivery1080` MP4 from the isolated child | E06, E07, M12 |
| Milestone 0 exit: live-playback decision recorded | E09 |
| Milestone 0 exit: font, `simd` and `unsafe_code` decisions recorded | `docs/design/motion-engine-spike.md`, checked by E03 (`manifest.json`) |
| Milestone 1 exit (shipped): save, play, restore after reload, partial streamed answers, existing kinds unchanged | `backend/crates/agents-server/tests/it/it_prism_server_save/motion.rs`; `frontend/apps/web/src/features/prisms/motion/motionPrism.test.tsx`; M01 |
| Milestone 2 exit: validation moved to `agents-motion` with `agents-prism` re-export; shipped behavior unchanged | E01; `backend/crates/agents-server/tests/it/it_prism_server_save/motion.rs` |
| Milestone 2 exit: web player on the engine, `draw.ts` and `evaluate.ts` removed, schema-1 evaluate cases unchanged | E01; `frontend/apps/web/src/features/prisms/motion/engineWorker.test.ts`; `frontend/apps/web/src/features/prisms/motion/motionPrism.test.tsx` |
| Milestone 2 exit: posters from the render child; `MOTION_MAX_SCHEMA=2` enabled after readers ship | E07; `backend/crates/agents-server/tests/it/it_prism_server_save/motion.rs` (schema-2 save gated by the setting) |
| Milestone 3 exit: frame, object and range anchors; invite enforcement; accessible review; re-anchoring | M03, M04, M05, M08, M09, M13 |
| Milestone 4 exit: scoped proposals, comparison and atomic acceptance; no unrelated edit slips in | M06, M07, M10, E08 |
| Milestone 5 exit: isolated, cancelable MP4 jobs with quotas, private delivery, audio alignment, one logical export per request | M10, M11, M12, E06, E07 |
| Milestone 6 exit: pilot scorecard and budgets | §9 budgets via E09 and the timings in `report.json` collected by `backend/crates/agents-eval/src/motion_render.rs`; `docs/design/motion-pilot-trials.md` |

## Appendix A. Changes from revision 1

Every statement of revision 1 that revision 2 changes or removes, with the reason. Statements not listed are unchanged. Additions are described in the sections themselves.

| # | Revision 1 statement (where) | Revision 2 | Reason |
|---|---|---|---|
| 1 | Intro: "The backend, HyperFrames integration, live model and MP4 jobs … are proposed work." | Names `agents-motion` instead of HyperFrames. | Owner decision 1: HyperFrames is dropped. |
| 2 | Invariant 6: "… assets and renderer build determine playback and output." | "… assets, packaged fonts and engine fingerprint …"; new invariant 7 (one engine for preview and export). | Decision 1 and 3: the engine build and font bytes are the determinants. |
| 3 | §2: "Implementation baseline is RantAI Agents `123b6eb`." | `6221eac`. | Milestone 1 is merged; the table now describes shipped code. |
| 4 | §2 Prism domain row: "Add `PrismKind::Motion` … Validate a typed scene graph …" | The kind is shipped; validation moves to `agents-motion`, `agents-prism` re-exports. | Decision 1: the engine owns schema validation. |
| 5 | §2 kind-check row: "Expand the kind checks on `prisms` and `chat_prism_bindings`." | Already done by migration `0064`; only the audit remains. | Shipped in milestone 1. |
| 6 | §2 artifact row: "Add paired Rust and Web fixtures." | Keep them in the existing shared `artifact-tags.json`. | Names the existing corpus instead of a new one. |
| 7 | §3 Source of truth: "A trusted compiler emits a HyperFrames project and a signed, version-specific map of layer identities, stacking and hit regions. Store these derived artifacts under the version hash and compiler fingerprint." | No compiled project or geometry map; the engine computes geometry from the scene; caches keyed by build key. | Decision 1: one engine evaluates the scene directly in both places, so a separate signed map has nothing to attest. |
| 8 | §3: "Sola uses the same schema with three 120-frame scenes." | Sola is a schema-2 scene in `motion-sola.json`. | Task: the Sola fixture uses gradients and transitions. |
| 9 | §3 box bullet: "Compose translation, rotation … and scale with optional parent transforms … Use an explicit mask for decorative cropping." | Parent transforms are groups and masks are defined (§11.6). | Decision 2: schema 2 specifies them. |
| 10 | §3 easing bullet: easing "is one of `linear`, `hold`, `outCubic`, `inOutCubic`." | Schema 2 adds `cubicBezier` and `spring`. | Decision 2. |
| 11 | §3 asset bullet: "Fonts resolve from a frozen design snapshot with packaged fallbacks … Hash … fonts, design revision, compiler and player/renderer versions into the derived build key." | Fonts resolve to the packaged files of §7.3; build key defined exactly (scene, assets, stills, font manifest, design revision, engine fingerprint). | Decisions 1 and 3. |
| 12 | §3: "Convert to seconds only at the adapter boundary. The HyperFrames schema describes timed clips … Compile one finite root timeline … Use the timeline as the single playback clock. Exclude wall time, live network lookups, unseeded randomness and infinite repeat." | Integer frames everywhere; seconds only for display, springs and the encoder; the exclusions are restated as determinism rule D1. | Decision 1: no HyperFrames timeline. |
| 13 | §4 Present then pin step 1: "Record version, build, seek sequence and frame." | Records the build key and requires an `exact` engine frame before accepting the click. | Decision 4: fast-path frames never anchor a pin. |
| 14 | §4 step 3: "Hit-test the frozen frame in reverse paint order against trusted geometry, clipping and alpha. Exclude decorations … A bitmap without child layers is one target." | Engine `hitTest` with geometric interior, clips, mask geometry and effective opacity; decorations are `selectable: false`; a group with `select: "group"` and an image are one target; nothing inside transition windows. | Per-pixel alpha would differ between the fast path and the engine; geometry is exact, cheap and identical on both targets. |
| 15 | §4 Adapter contract: "HyperFrames Player exposes seek, readiness and time updates … not assumed to be native HyperFrames events." | Removed; the adapter drives the engine worker. | Decision 1. |
| 16 | §4 Adapter table, `presented(seq, frame, geometryRevision)`; geometry row "Use the same matrix evaluator as the compiler. Ignore arbitrary selectors and untrusted messages requesting state changes." | Adds `exact`; geometry is answered by the painting engine instance; messages are schema-checked by generation and sequence. | Decisions 1 and 4. |
| 17 | §4: "Bind a channel to the mounted Prism … Validate source window, permitted origin … Never trust a string origin of `null` alone. Use a narrow, bound MessagePort for opaque frames … Follow the OWASP web messaging guidance." | Replaced by the same-origin module worker contract (no tokens, parent-validated messages). | No cross-origin frame exists any more; the worker runs only our engine. |
| 18 | §4: "If the adapter cannot confirm the exact paused frame, request a matching rendered proof still and matching geometry. Disable object pins until that pair is present." | If the engine cannot load, use server-rendered proof and stills, allow frame-only comments, disable object pins. | With the engine, an unconfirmable exact frame means the engine is unavailable. |
| 19 | §5 example: "`stage`: [0.76, 0.36]" and "The local demo uses design pixels internally." | `[0.7985, 0.3488]`, the projection in `motion-sola.json`; the demo sentence removed. | The example now matches the executable Sola fixture. |
| 20 | §5 `target.type`: "`layer` requires a stable visible layer …" | Also requires selectable (or a group with `select: "group"`) and a reference frame outside transition windows; stage resolved with the native engine. | Schema 2 selection and transitions. |
| 21 | §5 mapping rules 2 and 3 | Add ancestor transforms, transition windows and changed `parent`, `mask` or `clip`. | Schema 2 structures affect placement. |
| 22 | §5: poster "created by the trusted renderer". | Created by the native engine in the render worker. | Decision 1. |
| 23 | §6: "Bind a candidate digest to … compiler fingerprint." | `ENGINE_FINGERPRINT`. | Decision 1. |
| 24 | §6: "Allow `replaceText`, `replaceKeys`, `setStyle` …, `replaceApprovedAsset` and `setShotDuration`. The latter two require explicit approvals." | Extended allowlist (§11.14); `setParent` also requires approval. | Decision 2: the allowlist covers new properties. |
| 25 | §6 error paragraph: statuses only, "Do not reveal tenant data or interpreter stderr." | Names the registered code for each status; also never reveal renderer or encoder stderr. | Conventions require registered codes; `ffmpeg` is new. |
| 26 | §6 storage: exports store "job state". | "job status and stage", including build key and engine fingerprint. | Repository job-status convention. |
| 27 | §7 Rendering architecture: "Use a separate, pinned rendering worker for the proposed HyperFrames Producer pipeline. Keep the HTML composition contract behind an adapter. A failed spike can change the renderer without changing review anchors or the API." | The engine renders natively in the isolated worker. Anchors and API are unchanged. | Decision 1. |
| 28 | §7 step 1: "… sanitize or rasterize approved vectors and package fonts before handing work to the renderer." | Normalize images to canonical PNG; resolve fonts to packaged files. Vectors are schema path data, already validated. | Decisions 1 and 3; deterministic decoding. |
| 29 | §7 step 2: "Compile one asset-complete project. Package the exact animation runtime, browser build, fonts, media tooling, locale, timezone and device scale. Use a reproducible seed, fixed pixel ratio and a fixed frame clock. Capture frame `f` at `f/30` after readiness and font/image decode." | Evaluate frame `f` directly; determinism rules D1–D10 replace runtime pinning. | Decision 1: no browser capture. |
| 30 | §7 step 3: "Keep the existing isolated preview boundary … A renderer gets only the pinned assets and render instructions. Use a separate execution identity, fresh temporary workspace, read-only inputs, no outbound network, no browser session, no app cookies, no credentials and bounded CPU, memory, files and wall time." | The in-app player needs no preview sandbox because it runs no scene code; the export worker keeps every listed isolation property (§7.6). | Decision 1: the engine executes data, not programs. |
| 31 | §7 step 5: "Rendering options are narrowed to two presets for launch." (HyperFrames link) | Same two presets as fixed `ffmpeg` templates (§7.8). | Decision 1. |
| 32 | §7 Jobs: "`queued → preparing → rendering → encoding → verifying → ready`" and "canceled". | `status` `queued`/`running`/`succeeded`/`failed`/`cancelled` with a `stage`. | `docs/conventions.md` "Jobs, events and streams". |
| 33 | §7 Jobs: deduplicate by "… renderer fingerprint". | By build key, which contains `ENGINE_FINGERPRINT`. | Decision 1. |
| 34 | §7 Permissions: "Invite review may receive a sanitized object map for the invited version only." | Invite review receives the scene of the invited version only. | The engine needs the scene to hit-test; there is no separate object map (row 7). |
| 35 | §8 row "Browser cannot confirm interactive parity → Use the approved proof and verified stills." | Row reworded for an engine that cannot load or a font hash mismatch; new row for unavailable isolation. | Decision 1. |
| 36 | §9 M02 criterion: "Identical uncompressed frames in the pinned renderer." | Identical draw-list and raster hashes across runs and native/WebAssembly. | Decision 1. |
| 37 | §9 M11: "remove a font". | "supply a font whose hash does not match", plus the isolation self-test. | Fonts are packaged; the failure mode is a mismatched file. |
| 38 | §9 M12 criterion | Adds T4 per frame. | Testable encoder tolerance. |
| 39 | §9 instrumentation: "Use the three-shot fixture with packaged fonts and images". | Sola uses shapes and gradients only; images are measured with a `motion-scenes-v2.json` case. | Task: Sola needs no assets. |
| 40 | §9 release step 3: "Keep the previous compiler and renderer available for existing version fingerprints." | Keep every engine build by `ENGINE_FINGERPRINT`. | Decision 1. |
| 41 | §10: "Rendering and operations own the pinned worker image …" and "The first engineering ticket is the 360-frame renderer spike … pinned dependency manifest, a seekable composition, 360 frame comparisons, clean and annotated proof captures, a verified MP4, an isolation report and a measured cost table … It does not serve as a runtime compatibility result." | A Motion engine owner is added; milestone 0 is the engine spike with the deliverables listed in §10. | Decisions 1 and 4. |
| 42 | §11 title "Schema 1 decisions" and "where this section and the fixture disagree, the fixture wins". | §11 is the full contract; fixtures still win, and a disagreement is reported as a bug. | Task: §11 becomes the schema-2 contract. |
| 43 | §11: "No parent transforms, masks or audio in schema 1." | Kept for schema 1; schema 2 adds parents and masks; audio stays outside the scene. | Decision 2. |
| 44 | §11: "Colors are `#rrggbb`." | Kept for schema 1; schema 2 also accepts `#rrggbbaa` except for `background`. | Gradients and shadows need alpha. |
| 45 | §11: "A selectable layer whose `scaleX` or `scaleY` key is 0 is `invalid_transform`." | Kept; schema 2 also defines non-selectable layers, which may key zero scale. | Scale-in animations on decorations. |
| 46 | §11 error-code list | Moved into the single list of §12 with the schema-2 codes. | Task: one list. |
| 47 | §11: "Milestone 1 plays the film with a trusted web evaluator drawing typed scene data. HyperFrames enters at the export worker after the milestone 0 spike; the spike must show its frames match the evaluator's within the tolerance it records, or export uses the evaluator's renderer instead." | The engine replaces both the web evaluator and HyperFrames; tolerance tiers T0–T4 are fixed in §7.7. | Decisions 1 and 4. |
| 48 | Implicit in milestone 1: schema-1 text drawn by Canvas `fillText` with `textBaseline = "top"`, browser font stacks (`Geist`, Georgia, system fonts) and a long word kept on its own line. | Schema-1 text uses the layout of §11.8 (half-leading baseline, packaged faces, cluster breaking of over-long words). Evaluated values are unchanged; text pixels differ from the milestone-1 Canvas painter. | Decision 3 requires packaged fonts and one shaper; the Canvas painter's placement was never part of the contract. |
| 49 | `motion-scenes.json` case `schema 2 → schema_unsupported`. | Holds with `maxSchema` 1 (the shipped default); with `maxSchema` 2 that case is valid. The fixture file is unchanged. | Decision 2 makes schema 2 valid; the setting preserves rollout order. |

## Appendix B. Lead decisions on revision-2 open questions

Settled 16 December 2026. Where this appendix and an earlier section disagree, this appendix wins.

1. **Serif font.** Add Source Serif 4 (SIL OFL 1.1) as the packaged `brand-serif` face in milestone 0, with its licence file beside it. Milestone 0 is not blocked on anything else for fonts.
2. **Schema gate.** The validator takes `max_schema`. The server reads `MOTION_MAX_SCHEMA` (default `1`). Schema 2 is accepted only where it is `2`. Release step 1 raises it after every writer, worker and client handles schema 2. `motion-scenes.json` keeps asserting `schema_unsupported` for schema 2 under the default.
3. **`wasm-bindgen` and `unsafe`.** Bindings live in a separate thin crate `agents-motion-wasm`. Only that crate carries `#![allow(unsafe_code)]`, with the reason on the same line (code generated by `wasm-bindgen`). `agents-motion` itself stays free of `unsafe`.
4. **H.264 encoder licensing.** The encoder is a fixed configuration value, never a request field: `libx264` in the hosted service, which does not distribute the binary, and `libopenh264` (BSD) with an LGPL-only ffmpeg build in any image that is shipped to customers. Both use the same fixed argument templates in §7.8. Output verification (§7.9) and golden checks apply to both.
5. **Transitions.** Accepted as written: the outgoing shot holds its last frame during a transition, and object pins are disabled during transition frames. Frame and point comments stay available.
6. **Platform-math ban.** Enforced by a test inside `agents-motion`. The protected `clippy.toml` stays unchanged.
