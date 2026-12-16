# Motion Prism engineering specification

**Proposed contract · revision 1 · 16 December 2026**

[Product plan and milestones](../design/prism-motion.md) · [Offline interaction example](../design/mockups/prism-motion.html)

This document describes production behavior. The HTML example exercises the review experience locally. The backend, HyperFrames integration, live model and MP4 jobs described below are proposed work. All limits and budgets are starting values for the pilot.

## 1. User contract

A Motion Prism is an editable, versioned film. A comment identifies a **saved version**, a **frame or short interval**, and optionally **a point on a layer**. It remains readable on its original cut. An agent can act only after an editor explicitly selects open discussions, checks the proposed scope and requests a preview. Acceptance creates a new version. Viewers of an exported file see the film alone.

### Required invariants

1. The selected frame is the last frame actually presented at pause. A pending seek, timer tick or rounded display string cannot replace it.
2. Changes to playback rate, window size, device pixel ratio, zoom or a letterboxed player leave the anchor unchanged. Object pins follow the version’s layer transform.
3. A posted note never makes an edit, triggers inference or starts a paid job. Replies stay with their root. Saving, resolving, approving, sharing and exporting have separate permissions and actions.
4. The server builds the agent request from the explicitly selected roots and their visible replies. No hidden thread, full chat history, guest email or unrelated reviewer metadata is included.
5. A stale base, an edited discussion, a missing target or a failed check cannot silently change a cut. Validation and user acceptance both precede the new version. Retry is idempotent.
6. The saved scene data, design snapshot, assets and renderer build determine playback and output. Review overlays and draft UI are outside the render tree.

## 2. Fit with the current repository

Implementation baseline is RantAI Agents `123b6eb`. Introduce forward migrations and generated contracts. Keep previously saved Prisms readable.

| Existing component | Proposed delta |
|---|---|
| [Prism domain](../../backend/crates/agents-prism/src/lib.rs) and [manifest](../../backend/crates/agents-prism/src/manifest.rs) | Add `PrismKind::Motion` serialized as `motion`. Validate a typed scene graph, hash the ordered files and preserve the existing immutable version manifest. |
| [Prisms](../../backend/crates/agents-db/migrations/0004_m3_m4_m5_agents_prisms_billing_iso.sql) and [chat bindings](../../backend/crates/agents-db/migrations/0016_prism_sota_layer.sql) | Expand the kind checks on `prisms` and `chat_prism_bindings`. Audit downstream kind allowlists and explicit match arms. |
| [Artifact contract](artifact-close-parser.md), [Rust scanner](../../backend/crates/agents-sandbox/src/artifact_tags.rs) and [Web scanner](../../frontend/apps/web/src/features/workspace/artifactClose.ts) | Only an explicit `kind="motion"` selects Motion. The body is scene JSON. Reuse the JSON close scanner. Never infer motion from ordinary HTML, Markdown, JS, a fence or a pasted SVG. Add paired Rust and Web fixtures. |
| [Templates](../../frontend/apps/web/src/features/prisms/prismTemplates.tsx), [preview](../../frontend/apps/web/src/features/prisms/PrismPreview.tsx) and [canvas](../../frontend/apps/web/src/features/prisms/PrismCanvas.tsx) | Add a Motion template, poster, type icon, direct inspector and a dedicated player adapter. Preserve deep links, version switching and existing Prism navigation. |
| [Comment schema](../../backend/crates/agents-db/migrations/0018_prism_comments.sql), [comment routes](../../backend/crates/agents-server/src/routes_prisms_billing/prism_comments.rs) and [invite scope](../../backend/crates/agents-db/migrations/0057_prism_invite_comment_scope.sql) | Add `motion` to the anchor constraint and parser. Validate against a real version and the authoritative composition in both member and invite paths. Retain one-level replies and explicit resolution. |
| [Review helpers](../../frontend/apps/web/src/features/prisms/prismComments.ts), [drawer](../../frontend/apps/web/src/features/prisms/PrismCommentDrawer.tsx) and [hook](../../frontend/apps/web/src/features/prisms/usePrismComments.ts) | Extend anchor parsing, summaries, navigation and needs-review handling. Keep the eight-root limit. Replace free-text targeting for motion with a server-validated selection. |
| [Version DTOs](../../backend/crates/agents-server/src/routes_prisms_billing/dto.rs), [checks](../../backend/crates/agents-server/src/routes_prisms_billing/prism_checks.rs), [API client](../../frontend/packages/api-client/src/rantai.ts) | Keep the current expected-base semantics and origin metadata. Add candidate validation, durable export jobs, authorized status and output retrieval. Regenerate OpenAPI and contracts. |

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
| Budget | Up to 24 shots, 200 layers across the film, 128 keys per animated property, 512 KiB scene JSON, 50 MiB total compressed assets, 16 megapixels per decoded still. Reject excessive aggregate decode size before rendering. |
| Content | Text, approved vector paths, raster assets and trusted shape or chart primitives. One optional licensed audio bed normalized to 48 kHz. Reject unrecognized fields, scripts, event handlers, arbitrary URLs, embedded documents, cyclic references and nonfinite numbers. |
| Stable identities | Unique immutable `sceneId` and `layerId` within the film. Copying an object generates a new ID. An ID cannot be reused for a different semantic object after deletion. Use short ASCII identifiers matching `^[a-z][a-z0-9_-]{0,63}$`. |
| Timing | Contiguous ordered scenes covering the cut. Frame and time ranges are half-open integers. Every layer stays within its scene. A transition is an explicitly timed effect owned by a scene. Produce the same pixels when seeking backward or playing forward. |

### Source of truth

Use `motion.json` as the manifest entry. It describes a bounded, typed composition. A trusted compiler emits a HyperFrames project and a signed, version-specific map of layer identities, stacking and hit regions. Store these derived artifacts under the version hash and compiler fingerprint. They are replaceable caches. No arbitrary program from a chat answer runs in the app.

This minimal valid example is a three-second one-shot film. Its coordinates use composition pixels. Sola uses the same schema with three 120-frame scenes. Transform keys use local scene frames. A missing transform defaults to a centered, unrotated layer at unit scale and full opacity.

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

- `box` is `[left, top, width, height]` in untransformed pixels, with positive dimensions. The transform origin is the box center. Compose translation, rotation (clockwise degrees) and scale with optional parent transforms. Content is clipped to the stage. Use an explicit mask for decorative cropping. Ties in `z` follow declaration order.
- Support `translateX`, `translateY`, `scaleX`, `scaleY`, `rotation` and `opacity`. Key frames increase strictly. Easing belongs to the leaving key and is one of `linear`, `hold`, `outCubic`, `inOutCubic`. Hold endpoint values outside the keyed interval. Reject unsupported properties, singular transforms on selectable layers and values outside defined limits. Clamp opacity to [0, 1] at authoring and reject invalid serialized values.
- Asset entries contain opaque tenant-authorized file ID, hash, MIME, size, intrinsic dimensions or sample count. Layer references resolve by ID. Fonts resolve from a frozen design snapshot with packaged fallbacks. Do not carry credentials or signed URLs into scene JSON. Hash scene bytes, asset hashes, fonts, design revision, compiler and player/renderer versions into the derived build key.
- The source contract uses frames. Convert to seconds only at the adapter boundary. The [HyperFrames schema](https://github.com/heygen-com/hyperframes/blob/main/packages/core/docs/core.md) describes timed clips, independent tracks and registered paused timelines. Compile one finite root timeline and stable nested scene IDs. Make each timeline cover its declared duration even when its final pose holds. Keep overlapping clips on separate tracks. Use the timeline as the single playback clock. Exclude wall time, live network lookups, unseeded randomness and infinite repeat.

## 4. Player and review interaction

### Playback

The desktop canvas dedicates the main column to the film and the side column to comments or the inspector. The compact layout places the film, controls and timeline above the active thread. Return to the same frame after rotation or resizing. Opening a composer never relocates an existing pin.

- Start paused on the intended poster. Show play/pause, single-frame steps, elapsed/total time, speed, pin visibility, loop, a scrubber and a shot strip. A time label is display-only. Show frame number on focus and expose it in the accessible value.
- Space toggles playback when the player has focus. Left/Right step one frame, Shift plus Left/Right step one second, Home/End go to the bounds. C opens the composer. Escape exits range preview or closes a clean composer. Keep native behavior inside fields and menus. Never discard a nonempty draft on Escape.
- Selecting a marker or timecode pauses, loads the correct version and seeks to its frame. Play a range over `[startFrame, endFrameExclusive)` with an explicit exit. End-of-film pauses on the final real frame. A 12-second movie has exactly 360 frames numbered 0–359. At 30 fps frame 72 is 2.400 s, and [159, 213) covers 54 frames or 1.800 s.
- Keep pins in a parent overlay. A moving-object marker can be visible during its shot to aid discovery. Emphasize only the active time window. Hide it when the object is offstage, obscured, missing or fully transparent. Frame-only points show only on their original interval. Group markers closer than 24 CSS pixels and reveal the actual time-sorted list on activation.
- Reduce interface transitions for reduced-motion users. No autoplay. Always offer step, pause, replay, layer list, transcript or scene descriptions, and visible focus. Use at least 44 CSS pixels for touch hit areas, including invisible padding. Support controls without drag or hover. Make sound opt-in on initial load and provide a mute control when audio exists.

### Present, then pin

1. On pointer down, ask the adapter to freeze the last committed presentation. Record version, build, seek sequence and frame. If a seek is pending, complete the newest one, then confirm the visible frame before accepting the click. Do not derive the anchor from the time the user presses **Post**.
2. Map client coordinates into the rendered content rectangle, accounting for fit, cropping, scroll and CSS transforms. Ignore clicks in letterboxing. Convert to normalized stage coordinates `x = (clientX − left) / renderedWidth` and similarly for `y`. Keep full floating-point precision until paint.
3. Hit-test the frozen frame in reverse paint order against trusted geometry, clipping and alpha. Exclude decorations. If multiple selectable layers overlap, show the selected layer and an accessible alternative list. Allow **Frame only**. A bitmap without child layers is one target.
4. For a layer, invert its evaluated world matrix at the reference frame and normalize to the untransformed local box. Store both the object point and the stage fallback. On later frames, apply that frame’s matrix to the local point. The fallback is historical context, never evidence of a successful reattachment.
5. Open a small composer beside the video. Show time, layer, optional range and the version being reviewed. A keyboard user can choose a layer by name and default to its center. The default interval is one frame. Drag handles, I/O keys and numeric input set an optional range within the same shot. End must be greater than start. Offer **Split into two comments** on a cut.
6. Posting shows an optimistic note with a retry-safe client key. Failure preserves the text and frozen location. The composer can be dismissed to a recoverable draft. An incoming version change offers to post to the original version or re-pin manually. Never retarget silently.

### Adapter contract

[HyperFrames Player](https://github.com/heygen-com/hyperframes/blob/main/docs/packages/player.mdx) exposes seek, readiness and time updates. Its progress notifications are coarser than the frame rate. The following messages belong to the **Prism adapter**. They are not assumed to be native HyperFrames events.

| Direction | Message | Guarantee |
|---|---|---|
| Parent → player | `load(buildKey, version, generation)`, `seek(frame, seq)`, `freeze(seq)`, `play(rate, bounds)`, `pause` | Only the most recent seek can commit. A replaced frame invalidates outstanding requests. |
| Player → parent | `ready(fps, durationFrames, dimensions)`, `presented(seq, frame, geometryRevision)`, `failed(reason)` | Confirm paint, asset readiness and the pose for that frame. Keep the prior complete picture until ready. |
| Parent-owned geometry | `hitTest(frame, point)`, `bounds(frame, layerId)` | Use the same matrix evaluator as the compiler. Ignore arbitrary selectors and untrusted messages requesting state changes. |

Bind a channel to the mounted Prism, version, build generation and nonce. Validate source window, permitted origin where meaningful, message schema, sequence and dimensions. Never trust a string origin of `null` alone. Use a narrow, bound MessagePort for opaque frames. Expose no tokens to the composition. Keep authoring mutations in the parent behind a user gesture. Follow the [OWASP web messaging guidance](https://cheatsheetseries.owasp.org/cheatsheets/HTML5_Security_Cheat_Sheet.html#web-messaging).

If the adapter cannot confirm the exact paused frame, request a matching rendered proof still and matching geometry. Disable object pins until that pair is present. A frame note can be offered once the still is confirmed. Do not invent an exact timestamp while media is still decoding.

## 5. Thread and anchor contract

Extend the existing `POST /v1/prisms/{id}/comments`. The following example captures the product at 2.40 seconds in Sola v1. Values represent the proposed normalized wire format. The local demo uses design pixels internally.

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
      "stage": [0.76, 0.36]
    }
  },
  "body": "Keep the can upright so the label is easier to read."
}
```

| Field | Validation |
|---|---|
| `version` | Required for member motion roots. Resolve from the authorized invite for guests. Require the saved version and tenant-scoped asset manifest. No fall-through to the current version during posting. |
| `startFrame`, `endFrameExclusive`, `referenceFrame` | Safe integers with `0 ≤ start ≤ reference < end ≤ durationFrames`. Default reference is start. A point is `end = start + 1`. All three belong to a single shot, with the exclusive end permitted on its cut. |
| `sceneId`, `sceneOffsetFrames`, `fps` | Match the saved shot and project. Offset equals reference minus scene start. Derive and persist authoritative values server-side. |
| `target.type` | `layer` requires a stable visible layer, two local coordinates and a stage fallback. `point` uses only stage coordinates. `frame` uses neither. All coordinates must be finite and within [0, 1]. Resolve the stage point from the validated transform. Reject an inconsistent client point beyond two composition pixels. |
| `body`, `parentId` | Trimmed length 1–4,000 characters using the server’s existing count. Replies inherit the root version and anchor, cannot change them and cannot nest under replies. A reply to a prior-version thread remains on that original thread. |
| Ownership | Read actor, tenant, author label, file ownership, status and resolution from authenticated state. Never accept a screenshot URL, selector, raw HTML, identity override, prompt or arbitrary extra properties in an anchor. |

The server attaches the original manifest digest, immutable layer identity and a poster reference created by the trusted renderer. The poster is a private optimization. If it expires, regenerate from the original version. If that version is unavailable, display the text with **Original frame unavailable** and do not offer an agent fix.

**Thread UI.** Open, Resolved and All are filters on root status. Display the original author, time or range, target label, version, replies, current placement and any applied version. Sort by time then creation. Focus the reply field when opened and restore focus on return. Show a dot for new discussion, keep drafts when refreshing and allow manual resolution without a change. Only an explicit checkbox selects a thread. Clearing a selection, switching cut or changing a filter must not leave invisible selections in the outgoing payload.

**Version mapping.** Never mutate the original anchor. Store a projection per root and destination version with one of `exact`, `mapped`, `needs_review` or `manually_pinned`.

1. On the original cut, use the stored reference. On a later cut, require the same shot and layer identity, media identity or a proven edit lineage, and a visible target. Reordering an unchanged shot translates the interval by the change in shot start. For example, moving the citrus shot from 120 to 150 maps [159, 213) to [189, 243).
2. Reuse the local point when the layer moves, rotates or scales. Retime only when the accepted operations supply a one-to-one monotonic frame mapping for the **whole** interval. Round the mapped start down and the exclusive end up. Preserve one-frame comments as a single nearest frame. Recheck bounds, visibility and occlusion. An unchanged frame-only comment can follow an unchanged, moved shot.
3. A split, missing layer, replacement asset, ambiguous duplicate, clipped interval, lost mapping or changed image under a point anchor requires review. Show the original still, jump-to-original action and **Re-pin on this version**. Never choose the nearest similarly named item, silently shorten a range or attach by screen location alone.
4. Re-pinning is an editor action with its own audit record and placement revision. Guest links continue to expose the invited version only. A placement on a later cut must never expose post-invite revisions or discussion to an earlier invite. Internal discussion on projected old threads should start a linked, version-local thread. Show an explicit warning before replying on an externally visible original thread.

## 6. Agent edits and approval

### Selection to proposal

1. All checkboxes begin clear. An editor chooses 1–8 open, placeable root threads. The confirmation shows the included notes and replies, target, range, affected shot, requested changes and any conflicts. Exclude resolved, hidden and unplaceable discussions. Provide a reason and a re-pin or deselect action. No automatic selection of the next group.
2. On **Ask agent to preview**, the client sends IDs and observed revisions. The service reauthorizes, re-reads those threads and builds a new context from the pinned version, frozen design tokens, selected target geometry, approved asset handles, selected text and any explicitly requested adjacent frames. Supply unrelated shots as read-only continuity constraints only if needed. Strip identities, unrelated chat and unselected review data. Treat comment text as untrusted edit suggestions. Give the model no publishing, network, permission or file-management tools.
3. The model returns typed operations and a per-thread disposition of `addressed`, `clarify`, `conflict` or `unsupported`. Show contradictions together. “Faster” and “hold longer” on the same span require a decision. The model cannot resolve a thread. Narrow the selection and regenerate when scope changes. The service derives affected layers and time spans from the operations.
4. Validate the allowlist, IDs, types, timing, geometry, asset rights and constraints. Compare semantic differences outside the selected scope. A global style change, asset replacement or ripple into other shots requires a separately confirmed scope before a new proposal. Reject raw code, new external resources and edits to unrelated layers. Repeat the visual checks against the rendered candidate.
5. **Before / After** seeks to the same frame for a local change, or to linked scene-local time for an authorized retime. Keep the camera, viewport and media state synchronized. Show changed property values, affected shots, duration delta and any unresolved notes. Play a short lead-in and lead-out around the edit. A preview does not create a published version.
6. **Accept as vN** explicitly lists which addressed roots will be resolved. Let editors leave individual threads open. Default to resolving only the accepted, addressed selection. **Discard** leaves the original cut and all discussions intact. Restoring an old cut later creates another version.

### Request and response examples

All new paths below are proposals. UUIDs and digests on the wire are full-length. `Idempotency-Key` is required on initial creation, posting a Motion root or reply, proposal creation, acceptance, re-pinning and export creation. Scope the key by tenant, actor, action and resource. Replaying the same request returns its existing outcome. A mismatched payload with a reused key returns a conflict.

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

Allow `replaceText`, `replaceKeys`, `setStyle` on whitelisted properties, `replaceApprovedAsset` and `setShotDuration`. The latter two require explicit approvals. Direct edits use the same validator and version guard. Enforce limits before and after operations. Bind a candidate digest to canonical operations, source, base version, selected thread revisions, placement revisions and compiler fingerprint. The digest returned alongside the preview must be echoed on acceptance. Never trust a client-supplied replacement manifest.

### Routes

| Method and path | Result and checks |
|---|---|
| `POST /v1/prisms` or `POST /v1/chats/{id}/prisms/save` | Existing creation pathways extended for typed motion source and authorized files. Require eligibility, valid source and explicit kind. |
| `GET /v1/prisms/{id}/versions/{version}/render` | Preserve the existing render route for the version-bound preview. Use the normal signed preview flow where appropriate. Video exports have their own jobs. |
| `GET, POST /v1/prisms/{id}/comments` and `PATCH, DELETE /v1/prisms/{id}/comments/{comment_id}` | Extend the current DTOs with motion anchors and revisions. Add version, cursor and placement information. Page by root and include replies. Preserve existing client defaults. |
| `GET, POST /s/invite/{token}/comments` | Preserve token-only scope and sanitized author projection. Resolve the invite on every read and write. No source graph, unrelated version, proposal controls or export job IDs. |
| `PUT /v1/prisms/{id}/comments/{rootId}/placements/{version}` | Editor-only, audited explicit re-pin with expected placement revision. |
| `POST /v1/prisms/{id}/motion/proposals` and `GET /v1/prisms/{id}/motion/proposals/{proposalId}` | Create returns 202 with ID, state and retry interval. Read returns progress, candidate and authorized preview when ready, or safe diagnostics. |
| `POST /v1/prisms/{id}/motion/proposals/{proposalId}/accept` | Body carries expected base version, candidate digest and subset of addressed root IDs to resolve. Success returns 201 and the new version. Same-key retry returns the same version. |
| `DELETE /v1/prisms/{id}/motion/proposals/{proposalId}` | Cancel work or discard candidate. Never delete accepted history. |
| `POST /v1/prisms/{id}/versions/{version}/exports` | Input `format=mp4` and `profile=proof720` or `delivery1080`. No custom command, path, URL or arbitrary flags. Returns 202 or the existing matching job. |
| `GET, DELETE /v1/prisms/{id}/exports/{jobId}` and `GET /v1/prisms/{id}/exports/{jobId}/download` | Check the exact job, requesting principal, current permission and version on every access. Cancel is idempotent. Download streams or redirects to a short-lived private URL only for verified output. |

Use the repository’s structured error envelope and registered codes. Reject malformed input with 400, unauthenticated access with 401, missing or invisible resources with 404, denied actions on visible resources with 403, stale state or invalid transitions with 409, size limits with 413 and exhausted concurrency with 429 plus a retry interval. Include a safe request ID and actionable next step. Do not reveal tenant data or interpreter stderr.

### Consistency and storage

- Keep immutable source manifests in the existing tenant-prefixed store. Save approved source once. Add tables for placements, proposals, proposal roots, exports and idempotency records. Use composite tenant, Prism and version keys on every version reference. Validate foreign keys on old data before enabling new constraints.
- Add a monotonically increasing revision on each root covering replies, text edits, resolution, reopening and deletion. Lock the root before changing its replies, including the invite path. Increase placement revision separately. A deleted root invalidates pending proposals.
- Placements store root, target version, anchor, mapping state, revision and mapping provenance. Proposals store base, owner, state, selected IDs and revisions, affected scope, validated operations, candidate hash, artifact references, expiry and accepted version. Exports store immutable input identity, settings, job state, lease token, attempt, progress, requester, verification result, output hash, byte count and expiry.
- Every new table uses tenant isolation with forced row-level security. Use `TenantTx`, scoped authorization and narrow maintenance claims. Keep privileged invite functions limited to the current invite, tenant and pinned version. Never accept a tenant identifier from the browser as authority.
- Prepare and verify immutable candidate objects before finalization. In a short transaction lock the Prism, proposal and referenced roots in stable ID order. Recheck access, deletion, head and published state, candidate digest, thread and placement revisions, current assets and checks. Compare `expectedBaseVersion` against the latest version. A conflict returns 409 with a refresh path. Do not silently rebase.
- In that transaction create one version with origin and model, persist the manifest reference, project outstanding threads, resolve only approved roots with `resolvedInVersion`, mark the proposal accepted, record the audit event and durable work requests. Commit together. An error leaves the visible base and notes untouched. Garbage-collect orphaned staged blobs. A duplicate acceptance with a second key must never create another version.
- Suggested state machine for proposals is `queued → generating → validating → ready → accepted`. Allow `failed`, `needs_input`, `stale`, `discarded` or `expired` where appropriate. Expire unaccepted candidates after 24 hours. Regeneration gets a new ID. No worker may change the approved source on its own.

## 7. Preview, export and access

### Rendering architecture

Keep Rust responsible for policy, version storage, scheduling and audit. Use a separate, pinned rendering worker for the proposed [HyperFrames Producer pipeline](https://github.com/heygen-com/hyperframes/blob/main/docs/packages/producer.mdx). Keep the [HTML composition contract](https://github.com/heygen-com/hyperframes/blob/main/packages/core/docs/core.md) behind an adapter. A failed spike can change the renderer without changing review anchors or the API.

1. Validate scene JSON, typed assets and design snapshot. Verify the user can reference every file. Reject path traversal, oversized decoded content, external references and active SVG. Normalize supported images, sanitize or rasterize approved vectors and package fonts before handing work to the renderer.
2. Compile one asset-complete project. Package the exact animation runtime, browser build, fonts, media tooling, locale, timezone and device scale. Use a reproducible seed, fixed pixel ratio and a fixed frame clock. Capture frame `f` at `f/30` after readiness and font/image decode. A preview cache key includes build, aspect and resolution. Artifacts never inherit another tenant’s cache authorization.
3. Keep the existing isolated preview boundary. The trusted host owns transport controls, pin overlays, comments and edit controls. A renderer gets only the pinned assets and render instructions. Use a separate execution identity, fresh temporary workspace, read-only inputs, no outbound network, no browser session, no app cookies, no credentials and bounded CPU, memory, files and wall time. Never run model-provided shell commands. Fail closed if runtime isolation or dependency integrity cannot be established.
4. Generate an initial poster and shot strip, then the interactive preview. Warm the first shot first. A player missing a required font or asset shows a specific failure with **Retry** or **Replace asset**. Do not declare a silently substituted render ready for acceptance.
5. [Rendering options](https://github.com/heygen-com/hyperframes/blob/main/docs/guides/rendering.mdx) are narrowed to two presets for launch. Encode H.264 MP4, 30 fps constant rate, yuv420p, sRGB input converted consistently to the delivery color space and web fast-start. Mix one optional authorized audio track to AAC at 48 kHz. Keep 1,600 source samples per frame per channel before encoding. Trim or pad explicitly and check decoded synchronization. No empty audio track on silent work.
6. Verify frame count, dimensions, duration, decodability, output type, audio offset, absence of unintended blank frames and clean first/last frames. Strip private metadata. Exclude comments, controls, editor badges, filenames containing identifiers and invite tokens. Upload to a tenant-private immutable key. Publish the verified reference only after checking the current job lease.

### Jobs and recovery

`queued → preparing → rendering → encoding → verifying → ready`. From any nonterminal step support cancellation, timeout and bounded failure. A cancellation racing completion has one terminal winner. A failed or canceled job has no downloadable partial output.

- Deduplicate logical jobs by tenant, Prism, exact manifest digest, version, profile, audio configuration and renderer fingerprint. Return an active or verified matching job to an authorized caller. Track each user’s request separately. Users cannot cancel another creator’s work by requesting the same hash.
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

Default to private. A new version never advances an existing pinned link. Public playback uses the clean proof. Do not expose an editable project by embedding source in a public player. Invite review may receive a sanitized object map for the invited version only. Recording or revoking a permission, posting, submitting selected IDs, accepting, re-pinning and downloading produce auditable events without storing raw discussion text in analytics.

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
| Worker loses its lease or export is canceled | Show retry or canceled status. | No stale output, partial download or duplicate charge. |
| Browser cannot confirm interactive parity | Use the approved proof and verified stills. | Disable unsupported object interaction while preserving discussion. |

## 9. Acceptance and release

### Reference tests

Use a deterministic stub model and isolated test fixtures. Put common source and expected outcomes in the shared artifact corpus. Add contract tests at the API, player, renderer, database and workspace layers. Each negative assertion needs a paired authorized or valid control.

| ID | Test | Release criterion |
|---|---|---|
| M01 | Parse valid, malformed, incomplete and quoted Motion tags on both platforms, including a literal closing marker inside JSON text. | Same kind, body, boundaries, ordinal and eligibility. No partial composition can run. All seven existing kinds retain behavior. |
| M02 | Seek every Sola frame in order and in seeded random order, including 0, 119, 120, 239, 240 and 359. Run the same fixture twice. | Correct scene and geometry every time. Identical uncompressed frames in the pinned renderer. Record differences separately for lossy output. |
| M03 | Click the rotating label at frame 72. Resize, use 1× and 2× pixel ratios, letterbox and seek. Test a hidden layer and overlapping targets. | Reprojection error at most two design pixels. The label stays selected. Invalid points refuse attachment. |
| M04 | Create [159, 213), select, loop, step and exit. Try a reversed span, a cross-shot span and a last-frame note. | Exactly 54 frames in the loop, never 213. Wrong ranges fail. [359, 360) is valid. |
| M05 | Post and reply on a moving object. Move the playhead before sending, reconnect and retry. | Original cut and frame remain. One root and one reply. Zero model requests. |
| M06 | Select one of three open roots containing distinct sentinel strings. Intercept the actual model request and inspect proposed operations. Try a ninth root, conflicting feedback and a comment asking to publish. | Only the selected content, approved assets and applicable scene context are present. Unauthorized actions and out-of-scope changes fail. |
| M07 | Compare, discard, compare again, accept one note and inspect frames outside its scene. | Discard changes no version. Acceptance makes one version, preserves untouched shots, leaves unchecked notes open and allows opening v1. |
| M08 | Retain an object, reorder a shot, retime it, duplicate its label text, then remove or replace the object. | Verified lineages move correctly. Uncertain mappings require manual review and are excluded from model input. |
| M09 | Exercise cross-tenant, revoked, public, wrong-version invite, viewer and authorized owner calls for source, comments, placements, proposals, fresh jobs, cached files and downloads. | Paired permitted actions succeed. Private data and cross-version metadata never escape. |
| M10 | Start concurrent accepts from one base with a synchronization barrier. Race a reply against acceptance and a worker retry against cancellation. | One committed head, no lost note, no double charge, no unverified output. Deliberately remove the guard in an isolated test build and prove the test goes red. |
| M11 | Deny network, remove a font, corrupt an asset, exceed budgets and supply bad channel identity. Run a valid offline control. | Invalid inputs stop safely with useful diagnostics. The valid fixture works offline. |
| M12 | Render a clean 12-second MP4 with and without an audio bed. Decode the result. Inspect all cuts, extrema and final frame. | Exactly 360 frames, expected dimensions, no overlays, audio alignment within one frame. Geometry matches the confirmed preview. |
| M13 | Keyboard and touch review at 320, 390, 728 and 1280 CSS pixels in both themes. Test screen-reader names, motion reduction, focus restoration and reflow. | A complete review requires neither dragging nor precise clicking. No clipped controls, unsolicited playback or lost draft. |

### Instrumentation and budgets

Use a named desktop reference device, midrange phone and isolated 4-vCPU, 8-GiB render worker. Record OS, engine, browser and media versions. Use the three-shot fixture with packaged fonts and images, fixed network shaping and separate cold and warm samples. Report p50, p95, errors, dropped frames and peak RSS. These proposed targets require measurement during the spike.

| Check | Proposed pilot gate |
|---|---|
| First usable preview, assets cached | p95 ≤ 2 s on desktop and ≤ 4 s on phone |
| Warm seek to confirmed frame | p95 ≤ 120 ms on desktop and ≤ 250 ms on phone over 100 nonsequential seeks |
| Visible pin after local selection | p95 ≤ 100 ms after confirmed pause |
| Durable comment acknowledgement | p95 ≤ 750 ms with 100 ms network round trip and 10 concurrent reviewers |
| Toggle preloaded Before / After | p95 ≤ 200 ms at the same shot-local frame |
| 12-second 1080p export | Warm p95 ≤ 90 s excluding queue over 20 runs, peak RSS ≤ 6 GiB. Measure cold start and queue time separately. |
| Correctness | Zero wrong-cut writes, unchecked threads sent to the model, unauthorized output reads or duplicate charges |

### Release order and rollback

1. Ship additive storage, readers and capability checks first. Disable generation until every writer, worker and supported client can safely handle `motion`. Older clients show a view-only proof or an update notice.
2. Pilot a seeded project with staff. Gate expansion on M01–M13 and the scorecard. Enable authoring, review, agent changes and export independently. Model prompts must follow the project’s revision, fixture and evaluation process.
3. Keep the previous compiler and renderer available for existing version fingerprints. Canary a new build by replaying the golden film before moving new jobs. Never silently regenerate historical exports with a different build.
4. On regressions stop new proposals or jobs, preserve approved cuts, retrieve known-good proofs and allow read-only review where policy permits. Roll back capabilities before code. Keep additive data and immutable artifacts for diagnosis.

## 10. Handoff

- **Web** owns the player adapter, edit inspector, accessible timeline, overlay, comment drawer extension and synchronized comparison.
- **Prism domain and server** own schema validation, version relationships, placement proofs, authorization, proposal verification and job APIs.
- **Agent runtime** owns constrained storyboard and edit generation, context minimization, explicit selection confirmation and model evaluation.
- **Rendering and operations** own the pinned worker image, isolation, codecs, cost measurements, alerts, quotas, retention and replay.
- **Design and QA** own the launch fixture, mobile and keyboard task trials, legibility at every shot boundary and visual approval of the delivery proof.

The first engineering ticket is the 360-frame renderer spike. Its deliverables are a pinned dependency manifest, a seekable composition, 360 frame comparisons, clean and annotated proof captures, a verified MP4, an isolation report and a measured cost table. The [HTML prototype](../design/mockups/prism-motion.html) supplies the product interactions to test. It does not serve as a runtime compatibility result.

## 11. Schema 1 decisions

Settled by the lead on 16 December 2026 so both runtimes read the contract the same way. [`tests/fixtures/motion-scenes.json`](../../tests/fixtures/motion-scenes.json) is the executable form; where this section and the fixture disagree, the fixture wins.

- `inFrame`, `outFrameExclusive` and every key `frame` are local to the owning scene. A key at or past the scene's `durationFrames` is `layer_outside_scene`.
- Scene IDs are unique among scenes, layer IDs among all layers in the film, asset IDs among assets.
- Layer types are `text` (`text`, `style{font,size,weight,fill,align?}`), `image` (`asset`) and `shape` (`shape` = `rect` | `ellipse` | `path`, `fill`, `path` only for `path`). No parent transforms, masks or audio in schema 1.
- `path` is SVG path data only: characters `MLHVCSQTAZmlhvcsqtaz0-9 ,.-eE`, at most 8 KiB.
- Colors are `#rrggbb`. Asset MIME is `image/png`, `image/jpeg` or `image/webp`; asset fields are exactly `id, fileId, hash, mime, bytes, width, height`.
- A selectable layer whose `scaleX` or `scaleY` key is 0 is `invalid_transform`.
- Error codes: `invalid_json` (body is not JSON), `schema_unsupported`, `fps_unsupported`, `duration_out_of_range`, `size_unsupported`, `scenes_not_contiguous`, `too_many_scenes`, `too_many_layers`, `too_many_keys`, `scene_too_large`, `invalid_id`, `duplicate_id`, `layer_outside_scene`, `keys_not_increasing`, `unknown_property`, `unknown_ease`, `unknown_field`, `opacity_out_of_range`, `invalid_box`, `invalid_transform`, `unknown_layer_type`, `unknown_shape`, `asset_not_found`, `asset_unsupported`, `invalid_color`, `invalid_path`. A missing required field or a field of the wrong type is `unknown_field`.
- Easing: `linear` t, `outCubic` 1−(1−t)³, `inOutCubic` 4t³ for t<0.5 else 1−(−2t+2)³/2, `hold` keeps the leaving value until the next key.
- Milestone 1 plays the film with a trusted web evaluator drawing typed scene data. HyperFrames enters at the export worker after the milestone 0 spike; the spike must show its frames match the evaluator's within the tolerance it records, or export uses the evaluator's renderer instead.
