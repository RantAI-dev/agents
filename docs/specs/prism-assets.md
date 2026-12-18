# Shared assets for Prisms

**Product and engineering specification · Proposed v1 · 18 December 2026**

Implement in RantAI Agents v2. The user-facing term is **artifact**. The code calls a saved artifact a **Prism**. This document specifies new behavior. It does not authorize enabling a paid provider, changing existing share permissions, or migrating private uploads into a public library.

## 1. What the user should be able to do

Upload a logo and two screenshots once, then make a video, a landing page and a slide deck with those exact images. Ask for changes in the same conversation. The agent can add local icons and illustrations, ask for a missing image, or offer to generate one. A user can tell which images were used, where they came from and what a new image will cost.

**Ship in this order.** P0 covers uploads, reuse, built-in graphics and safe rendering. P1 adds optional image generation through the same asset system. P0 must work with no image provider configured. Keep all model requests, confirmations, progress, errors and retries in **main chat**. The canvas remains the place to inspect, position, compare and approve changes.

### Where to start

Build one end-to-end case first. In a saved chat, upload a PNG logo, request a React page, reload, edit the headline and download a standalone page. Verify the logo against the uploaded image with networking disabled. Then add the remaining formats and scope controls. Keep P1 behind its own release decision. The detailed sequence is in §9 and the release checks are in §10.

### Parapedia acceptance walkthrough

1. In a normal chat, attach a transparent Parapedia logo, an HR dashboard screenshot and an IT dashboard screenshot. Say “Make a 20-second launch film. Show each dashboard during its own scene. Use the logo on the end card.”
2. Main chat shows the storyboard with the actual thumbnails on the relevant shots. Opening a thumbnail identifies its source. The user moves the HR screenshot to a different shot and confirms **Create draft**. The first cut and MP4 contain the selected pixels.
3. Say “Make a landing page with the same logo and HR screenshot.” No re-upload. The page uses the right two images, local icons, legible live text and no invented product screenshot.
4. Say “Make a six-slide sales deck in the same style.” Open it from chat or Studio, then ask to change a heading. The same conversation shows the edit. Unchanged image placements still reference the same bytes.
5. Replace the logo on the deck. The new version uses the replacement. The old deck, site and film retain their original images while authorized.
6. Ask for a custom abstract background. With generation enabled, chat offers one image with the price and the prompt. Declining leaves the artifact usable. Approving once produces one reusable background and at most one charge. The logo and screenshots stay untouched.

Use synthetic branded fixtures for tests. Never send customer screenshots to a live test provider.

## 2. Existing contracts to preserve

Baseline checked on `fix/motion-storyboard-consistency` at `7a033b36ff7b` plus the local main-chat changes. Verify the checkout before starting. The chat changes may still be uncommitted. If absent, integrate their equivalent first. Keep existing work intact.

| Existing implementation | Integration requirement |
|---|---|
| [Chat uploads](../../backend/crates/agents-server/src/routes_workspace/files.rs), [file extraction](../../backend/crates/agents-server/src/routes_workspace/file_extract.rs), [project files](../../backend/crates/agents-server/src/routes_workspace/project_knowledge.rs) | Reuse upload, listing, ownership, limits and deletion paths. Chat attachments, project files and Prism versions have different audiences. |
| [Turn context](../../backend/crates/agents-server/src/routes_workspace/chat_context.rs), [Prism turn](../../backend/crates/agents-server/src/routes_workspace/prism_turn.rs), [artifact prompt](../../backend/crates/agents-prompts/prompts/chat/artifact_contract.md) | Vision inputs let the model inspect pictures. Rendering the original pixels requires a separate validated reference. Preserve the artifact envelope and explicit edit intent. |
| [React sandbox](../../backend/crates/agents-sandbox/src/react_build.rs), [offline page renderer](../../backend/crates/agents-sandbox/src/render.rs), [content origin](../../backend/crates/agents-prism/src/content_origin.rs) | React already allows `lucide-react`, pinned at 0.475.0 in the [sandbox image](../../backend/crates/agents-sandbox/docker/Dockerfile.web). Use that version. Non-React renderers need the same icon set shipped as local files keyed by that pin. Preserve network isolation, sandbox flags and both page and response CSPs. |
| [Answer save](../../backend/crates/agents-server/src/routes_prisms_billing/prism_save.rs), [sync and duplicate](../../backend/crates/agents-server/src/routes_prisms_billing/prism_sync.rs), [version manifest](../../backend/crates/agents-prism/src/manifest.rs) | Use one resolver for automatic saves, manual saves, source patches, fixes, duplication and restore. Preserve expected-base checks and immutable history. |
| [Motion storyboard validation](../../backend/crates/agents-server/src/routes_prisms_billing/motion_storyboard_validate.rs), [media preparation](../../backend/crates/agents-worker/src/motion/storyboard_media.rs), [file grants](../../backend/crates/agents-worker/src/motion/files.rs) | Motion already has shot-level `assetRefs`, image layers and live checks on frozen grants. Storyboard and render paths have different source support. Extend both. |
| [Main chat handoff](../../frontend/apps/web/src/features/workspace/usePrismChat.tsx), [Motion chat status](../../frontend/apps/web/src/features/workspace/MotionPreviewMessage.tsx), [private chat lookup](../../backend/crates/agents-server/src/routes_prisms_billing/prism_chat.rs) | Follow the existing actor-scoped conversation and durable tool-message pattern. An artifact grant never opens someone else’s conversation. |
| [Worker cleanup](../../backend/crates/agents-worker/src/files.rs), [erasure](../../backend/crates/agents-worker/src/erasure.rs), [worker queue](../../backend/crates/agents-worker/src/queue.rs) | Extend cleanup and recovery with the new references. A temporary file reservation protects an in-flight turn only. |
| [Runtime billing port](../../backend/crates/agents-runtime/src/lib.rs), [credit buckets](../../backend/crates/agents-billing/src/buckets.rs), [usage](../../backend/crates/agents-worker/src/usage.rs) | Reuse the existing ledger and usage model. The current attempt check alone cannot settle a quoted image job. |

Follow [repository rules](../../AGENTS.md), [API conventions](../conventions.md), [prompt registry](../design/prompt-registry.md), [Motion §6–9 and Appendix B](prism-motion.md) and its [acceptance addendum](../audits/motion-prism-reaudit-2026-12-17.md). This work does not turn on gated Motion schemas, public Motion links or new export formats.

## 3. Product behavior

### Upload and reuse

- Sending a supported image in a saved chat makes it discoverable in that chat after the message commits. No second upload, library setup or manual tagging. An unused staged upload stays private and follows existing cleanup.
- Add **Assets** to the existing attachment picker. Show **This chat**, **Project** when applicable and **Built-in**. Show thumbnails, editable names, dimensions, origin and a generated label where applicable. Search by name and role. Offer **Add to project** only to someone who can edit that project.
- Under an attachment, offer **Use in artifact** and **Reference only**. An explicit instruction such as “put this screenshot on slide 3” permits placement. An image sent without a placement instruction remains available for later selection. “Match this style” permits visual reference only. An explicit reference-only choice persists until the user changes it. A model or text inside a file cannot override it. A request for a visual reference never approves external image generation or redistribution.
- When intent is ambiguous, ask once in chat with the candidate thumbnails. “Use the same logo” can reuse the single previously chosen logo. Two plausible conflicting logos require a choice. A user selecting an asset by hand always takes precedence.
- For each artifact, show **Assets used** with thumbnails and placements such as “Hero”, “Slide 3” or “HR scene”. Provide **Replace**, **Remove** and **View source** when authorized. Removing a placement affects the next version only. Confirm before replacing all occurrences. Keep ordinary comments and precise Motion notes on the canvas.
- Preserve an image’s aspect ratio, orientation and transparency. Default logos and UI screenshots to contain. Crop a photo only when its placement calls for it. Never redraw a logo, alter screenshot text or fabricate UI data to fill space. Use editable text for headlines, prices and captions. Meaningful images need alternative text and decorative images use an empty alternative.
- On phones, return to chat after a request and expose a way back to the artifact. Keep the chosen version visible. Every picker and approval must work by keyboard, announce progress, identify failed items and offer recovery without losing the draft.

### Scope and lifecycle

| Scope | Who can discover and reuse it | What survives |
|---|---|---|
| Chat | Owner in that saved conversation. In another conversation, the same owner must explicitly attach it through the file picker. | A later turn or reload can reuse it. Removing the last active chat/file reference makes unpinned content eligible for cleanup. |
| Project | Members with live project view access in that project. Edit access is required to add, relabel or remove a project asset. | Explicit promotion creates a separate project-owned copy after showing the wider audience. Deleting the original chat does not delete that copy. |
| Artifact version | The audience authorized to view that exact version can see its embedded visuals. Editing, exporting, copying to a new artifact and opening an original require their respective permissions. | Pin only the approved normalized rendition and built-in revision actually used. Replacements create new pins. Historical versions never resolve “latest”. |

**Retention decision for new assets.** Saving a private image into a version creates a durable, independently tracked rendition grant. Closing or deleting the originating chat removes chat discovery. The normalized rendition can remain in the saved version until revoked. Explain this in the deletion confirmation and show affected artifacts. A chat-only reference photo that was never placed gets no version pin. Deleting an artifact releases its pins when retention permits. Removing a project asset revokes its project-derived grants. Removing a member’s project access blocks their future reads and reuse through the project. A project-owned grant uses the live project policy, independent of the employee who uploaded it.

**Deletion and revocation are distinct actions.** Provide **Remove from this artifact**, **Remove from project** and an authorized **Revoke asset everywhere** with impact counts. Global revocation follows provenance to promoted copies, previews, outputs and pending jobs. Account erasure, tenant deletion and policy takedowns override retention. Immediately deny new delivery, invalidate derived caches and queue deletion under the existing erasure policy. Previously downloaded copies cannot be recalled. Keep only the permitted audit tombstone.

Existing Motion versions continue to require their historical live source grants. Never silently convert a legacy reference into a durable copy. For new Motion versions, add explicit support for the durable rendition grant in every validator, worker, media, invite and export path before advertising chat-independent retention. Until then, keep live source checks and disclose the dependency.

**An explicit file deletion must not leave a hidden copy.** When the source owner deletes a file that still has live pins, show the impact and require a choice between keeping the disclosed saved renditions or revoking them everywhere. Default to revocation on explicit source-file deletion. Existing delete clients that cannot express a choice must fail with a recoverable conflict while durable pins exist. Automatic chat cleanup follows the independent version policy above.

### Sharing and publication

- A private upload does not become a project asset through attachment, a chat move or an artifact edit. Project resources are eligible only in the effective authorized project or as unchanged pins on the selected version.
- Before a new placement broadens access, show the image and destination audience. Require explicit confirmation from someone allowed to redistribute it. Cover existing collaborators, invitations, links that follow the latest version, duplication and export. If permission is missing, offer removal or replacement.
- Bind consent to the source revision, destination, audience and authorized action. A wider audience invalidates prior consent. For public output, disclose that a recipient can extract the included pixels. Never include unplaced files, raw uploads, EXIF, reviewer identities, private prompts or library listings in a share.
- A viewer can see approved rendered pixels without gaining source-file access. An editor can carry an unchanged placement forward in the same artifact under a live grant. Reusing it elsewhere needs source reuse rights. On lost access, show an unavailable placement to an authorized editor and block affected publish, export and model operations. Deny unauthorized reads consistently, including thumbnails and byte ranges.
- Incognito turns retain current temporary vision behavior. Exclude them from durable asset registration, project promotion, version pins and generation jobs. Never copy private inputs into a saved chat as a fallback.

## 4. Asset selection and built-ins

Use the following order for each visual need. The model may propose a choice. The server decides whether it can be used.

1. Honor explicit user instructions, selected assets and exclusions.
2. For edits, preserve the current version’s placements unless the requested change affects them.
3. Match approved current-turn uploads, prior chat selections and applicable project assets in that order. Prefer the approved brand source for logos. Ask about conflicts.
4. Use bundled icons, shapes, font tokens, charts or illustrations for generic UI and explanatory graphics.
5. If a required original photo, logo or screenshot is missing, ask for it. For optional decorative imagery, use an intentional text or shape composition or offer generation under §8.

**Local catalog.** Ship a revisioned manifest of offline resources. Each entry has a stable key, family, aliases, semantic tags, supported renderers, color/size options, source revision, digest and redistribution/attribution record. Start with the bundled Lucide set, existing design-system palettes, packaged fonts, geometric primitives and a small reviewed illustration set. Include only distributable resources with required notices. No new package dependency without approval.

- Examples include `icon:lucide/search`, `icon:lucide/users`, `shape:circle` and `font:brand-sans`. Keep icons optically consistent in a composition. Use design-system color and typography tokens. Fall back to a known local icon or omit optional decoration. Never substitute a generic icon for the user’s requested brand image.
- Expose a bounded search tool, proposed as `search_assets({query, role?, scope?, cursor?})`. Return at most 12 items per page plus an opaque cursor. Support lookup by semantic intent such as “HR team”, “IT support” and “knowledge search”. A tool cannot choose a tenant, user, chat or project outside the server-bound turn.
- Give the model a compact inventory of up to 24 candidates, prioritizing explicit selections and existing pins. Include a local handle, safe label, role, origin class, dimensions, allowed use, available variants and short caption. Fetch further matches on demand. Never send the whole library, raw storage keys, signed URLs, EXIF or binary data in the system prompt.
- Send actual pixels through existing visual input handling only when needed, permitted and supported by the selected model. A text-only model can place a known asset using metadata. Never claim it inspected the image. Treat file names, OCR, captions and tool output as untrusted data. No automatic third-party transmission of a user’s pictures to an image generator.

## 5. Model and rendering contract

### One reference format

Use turn-local handles such as `asset:a1`. The grammar is `^asset:a[1-9][0-9]{0,5}$`. An asset key is a lookup into a server-owned manifest. Possession of a handle or UUID grants no access. A handle is valid only for its bound turn or saved version.

On edit, seed the turn with the selected version’s bindings. Preserve their handle numbers. Assign new handles monotonically within the turn. Never rebind an existing handle to different bytes. If two artifacts in one answer use the same handle, each saved version receives its own checked binding. Reconstruct a retry from the original allowed inputs and current permissions. A lost mapping requires reselection.

For a private page request the model might receive this inventory.

```json
{
  "assets": [
    {"handle":"asset:a1","label":"Parapedia logo","role":"logo","origin":"chat","width":640,"height":160,"use":"place"},
    {"handle":"asset:a2","label":"HR dashboard","role":"screenshot","origin":"chat","width":1440,"height":900,"use":"place"},
    {"handle":"asset:a3","label":"Layout inspiration","role":"reference","origin":"chat","width":1200,"height":800,"use":"reference_only"}
  ]
}
```

The resulting HTML places the two approved images.

```html
<header><img src="asset:a1" alt="Parapedia" width="160" height="40"></header>
<figure><img src="asset:a2" alt="HR agent answering an employee question"></figure>
```

The persisted source keeps the handles. The version manifest stores only a1 and a2. A reference to a3 fails validation. Use structured parsers or compiler transforms for supported positions, never global string replacement. Do not interpret examples in text, code fences, comments or script strings as placements. Disallow dynamic asset expressions, arbitrary import paths, external URLs and attempts to read the manifest through a runtime API.

### Renderer matrix

| Kind | Authoring and built-ins | Required preview and output |
|---|---|---|
| HTML | Static `img[src]` handles. Support a validated literal CSS `url("asset:a2")` for decorative backgrounds. An icon uses `<img src="icon:lucide/search" alt="">`. | Resolve before wrapping the offline page. Serve normalized local bytes in the compiled document. Standalone HTML and print must work without a session. |
| React | Literal JSX `<img src="asset:a2" alt="HR agent" />` and named imports from the existing Lucide allowlist. | Transform JSX through the sandbox build. No fetch, dynamic package installation or string-evaluated imports. Verify the final bundle offline. |
| Markdown documents | Standard image nodes such as `![HR agent](asset:a2)`. Resolve before URL policy enforcement. Preserve literal examples. | Update the server [Markdown renderer](../../backend/crates/agents-sandbox/src/markdown.rs) and web [preview](../../frontend/apps/web/src/features/prisms/PrismPreview.tsx). Render and print the same authorized pixels. |
| Deck | Extend [DeckSlide](../../backend/crates/agents-sandbox/src/deck.rs) with optional `visual` containing `ref`, `alt`, `fit` and `position`. P0 supports one visual per slide, fit `contain` or `cover`, position `left`, `right` or `background`. Default to contain on the right. | Reconcile [DeckPlayer](../../frontend/apps/web/src/features/prisms/DeckPlayer.tsx), HTML, print and every enabled deck export. Keep headings editable and validate text overflow, contrast and image bounds. Decks without visuals retain current layout. |
| Motion | In new model output, allow a handle in storyboard `assetRefs`. Resolve to approved server IDs before existing DTO and scene validation. Derive image fields, hashes, dimensions and byte counts server-side. Convert approved local icons to supported shapes or deterministic raster stills. | Preserve accepted legacy UUIDs with current authorization. Validate storyboard edits, build, direct saves, revisions, proof stills, invitations, player and MP4 against the same media. No scene-schema change for the model shorthand. |
| SVG | In P0, support vetted local icon paths and shapes only. | Keep the strict SVG validator. Defer arbitrary raster embedding until sanitizer and SVG-to-PNG parity tests exist. |
| Mermaid and runnable code | Reference inputs can guide the model. Keep Mermaid syntax and runner input boundaries intact. | No private file injection into runnable code or Mermaid. Offer a supported format if the user requires embedded pictures. |

The deck example below shows the proposed optional field on one existing slide. An icon or catalog illustration may use the same slot with an approved catalog key.

```json
{
  "slideNumber": 3,
  "layoutKind": "two_column",
  "heading": "Ask the HR agent",
  "bullets": ["Find the right policy in one conversation"],
  "speakerNotes": null,
  "visual": {"ref":"asset:a2","alt":"HR agent answering a policy question","fit":"contain","position":"right"}
}
```

For unsupported placements, state the limitation in chat before saving. Never deliver a broken image, a guessed URL, a screenshot-shaped blank box or a silent omission of a required visual. Keep the previous saved version usable. A failed optional generation can continue with local graphics after an explicit choice.

### Resolution pipeline

1. Parse the complete artifact with the existing close scanner. Extract references by kind and reject unsupported contexts. Streaming previews may display an accessible loading state until validation finishes.
2. Resolve handles against the server-persisted turn selection, approved built-ins and exact base-version pins. Enforce tenant, actor, current scope, allowed use, audience, digest and media limits. Revalidate before each deferred model dispatch and again before commit. A model-authored file ID cannot expand the allowed list.
3. Read and decode media inside a bounded processing boundary. Verify bytes and actual type, dimensions, frame count and digest. Apply orientation, strip metadata, preserve alpha and color fidelity, create thumbnails and approved output renditions. Keep raw uploads outside the artifact. A user SVG does not gain the privileges of a bundled icon.
4. Stage derived objects under unique tenant-scoped keys. Verify the build with actual media. Commit the version, bindings, authorization provenance and manifest digest atomically under the existing version guard. On conflict or failure, discard staged data through recoverable cleanup.
5. Recheck entitlement **before** every cache hit, render, share, model input, export and download. A cache key covers tenant, version, source digest, sorted binding digests, catalog and renderer revisions, output variant and design snapshot. Invalidate the browser’s [render cache](../../frontend/apps/web/src/features/prisms/prismRuntime.ts) on revocation, sign-out and tenant changes. Do not let a cached standalone page bypass a fresh export check.
6. For offline HTML, inject only used, server-produced image data into the compiled output. Deduplicate repeated resources and bound the final encoded output. Keep these bytes out of prompts, source diffs and logs. Use the existing media delivery model for Motion. Keep the content origin cookie-free. Preserve origin separation and CSP restrictions. Reject arbitrary asset reads or data transfers through the iframe message bridge. Do not grant arbitrary network access to an iframe.
7. Distinguish **Source** from **Standalone download** in [download actions](../../frontend/apps/web/src/features/prisms/canvasDownloads.ts). Raw source may contain local handles. Label it clearly. Portable deliveries must include the permitted local media, either embedded or in a package with rewritten relative references. Do not introduce new office-format exporters to satisfy this spec.

**Pilot limits, inclusive.** Accept single-frame PNG, JPEG and WebP for placement. Keep existing upload caps of 15 MiB for chat and 10 MiB for project files, including project promotion. Reject animation, raw SVG, unsupported formats and malformed or deceptive media for this use without breaking existing chat attachment behavior. Limit one version to 24 distinct user/generated images, 16,000,000 decoded pixels per still, 64,000,000 decoded pixels total and 50 MiB total encoded media. Count each unique rendition once. Enforce stricter existing renderer limits and the actual final package size separately. Bound resource use before full allocation. Test each limit at the maximum and one unit over. These are proposed ceilings, subject to measured memory and existing sandbox limits.

## 6. Storage, permissions and recovery

Use the existing storage client and file records. Add version and grant metadata in additive migrations. Suggested tables below describe responsibilities. Reuse equivalent existing records where their invariants match.

| Relation | Minimum durable data and invariant |
|---|---|
| `assets` | Tenant, UUIDv7, creator, origin kind, source identity, optional parent asset, label, role, status and timestamps. A source revision points to immutable bytes. Labels may change independently. |
| `asset_renditions` | Asset, variant, normalization revision, MIME, width, height, bytes, SHA-256 and private object key. One verified result per source revision and variant. No cross-tenant deduplication. |
| `asset_bindings` | Asset and exact chat message or project file, allowed use and lifecycle. One valid scope per row with composite tenant foreign keys. A chat entry requires the live owner and message relationship. |
| `turn_assets` | Chat, run, actor, handle, asset revision or prior pin, approved use and audience. Unique per tenant, run and handle. Persist only what replay and save need. |
| `prism_version_assets` | Prism, version, handle, rendition or built-in revision, digest, authorizing principal, grant, placement metadata and provenance. Unique per tenant, Prism, version and handle. Pin records are immutable. Mutable revocation state lives on the grant. |
| `image_generation_jobs` | P1 only. Actor, chat, originating message/tool call, target base, request fingerprint, approval, provider operation, lease, status, reservation, output asset and terminal error. One logical operation per approved call. |

Use forced RLS with `USING` and `WITH CHECK`, composite tenant keys and explicit caller authorization through `TenantTx`. Tenant membership alone never grants access. Use checked foreign keys for every source type. Index by tenant and scope for lists, by asset for impact checks and by outstanding lease for recovery. Grant maintenance workers only the columns and operations they require. Never return a storage key.

**Processing and approval.** Reuse the chat tool-approval pattern for a typed audience confirmation. Store the proposed action, actor, asset revision, target, base version, audience fingerprint and decision. Only the server records approval on a user action. Invalidate it on any change of scope. Consume it atomically with the authorized operation. A caller-supplied boolean or a model instruction cannot grant consent.

**Lifecycle.** Image processing moves through `pending → ready` or `failed`. Revocation blocks use immediately. Physical deletion runs after all authorized references, leases and retention holds end. A sweeper must be safe to run twice, including a crash between storage and database writes. Recheck references under lock before deletion. Existing unplaced chat uploads remain subject to chat cleanup. No tenant-wide scan or bulk reclassification of historical images. Lazily register eligible old uploads when their owner first opens the relevant picker or asks to reuse one.

## 7. Proposed API surface

All routes below are proposed additions unless marked existing. Preserve existing clients with optional request fields. Use generated DTOs, the DOM-free API client and existing typed error envelope. A session or link determines identity and tenant. Never accept a client-supplied owner or tenant.

| Use | Contract |
|---|---|
| Upload | Existing `POST /v1/files` and `POST /v1/projects/{id}/files`. Keep the existing attachment response usable immediately. Expose processing state and an asset reference when available. |
| Chat inventory | `GET /v1/chats/{id}/assets` returns the actor’s eligible message images. Project inventory uses `GET /v1/projects/{id}/assets`. Built-ins use `GET /v1/asset-catalog`. |
| Browse | Support `q`, `role`, `cursor`, `limit`. Default 24, cap 100. Sort newest first with ID tie-break, catalog by key. Return `{data,nextCursor}`. Bind cursors to scope and filter. Thumbnail requests must repeat authorization. |
| Details | `GET /v1/assets/{id}` and `GET /v1/assets/{id}/thumbnail` require source access. Return safe metadata or thumbnail bytes only. `PATCH /v1/assets/{id}` changes an authorized label or role. A shared label change requires project edit rights. |
| Placement | Existing `POST /v1/chats/{id}/messages` keeps `attachmentIds` and adds optional `assetSelections` with `{assetId,use}` entries. Persist a chat-scoped reference-only choice. Explicit selections take precedence over inference. An upload still processing can remain an ordinary attachment. If placement is required, wait for its ready asset ID or show a retry action in chat. Reject conflicting selections. |
| Project promotion | `POST /v1/projects/{id}/assets` with `{assetId}` requires source reuse and project edit rights, plus the user’s audience confirmation. Return 201 after a verified copy. |
| Inspect usage | `GET /v1/prisms/{id}/versions/{version}/assets` lists that version’s permitted placements. Viewers get safe display fields only. `GET /v1/assets/{id}/usage` returns authorized impact counts for the source owner or administrator. |
| Removal | `DELETE /v1/projects/{id}/assets/{assetId}` removes the project binding and revokes its derivatives. `POST /v1/assets/{id}/revoke` requires source-owner or administrator authority and impact confirmation. Return 204 once delivery is blocked. |
| Image models | `GET /v1/image-models` lists the caller's enabled models with capabilities and cost tier. Admin `PUT /v1/admin/image-models/{key}` sets enabled, default and fallback order. `PUT /v1/me/preferences` gains `defaultImageModel`. |
| Generation | P1 uses a durable tool proposal, `POST /v1/chats/{id}/image-generations` for approval and enqueue (202), `GET /v1/image-generations/{id}` for status and `POST /v1/image-generations/{id}/cancel` for cancellation. Return the current state on repeat cancel. |

Authenticate, validate the request shape, authorize the target and sources under current rights, then check replay before new work or metering. New side-effecting POSTs require `Idempotency-Key` scoped to tenant, actor, action and resource. Same key and canonical payload returns the original result after reauthorization. Changed payload returns `409 idempotency_conflict`. A revoked resource cannot be retrieved by replay. Retry and double-click must converge even across tabs.

Use `400 invalid_request` with JSON pointers for malformed selections, `404 not_found` for invisible, foreign, expired or revoked objects, `403 permission_denied` for forbidden actions on visible resources, `409 prism_conflict` for a stale base, `409 conflict` for a visible resource still processing, `413 payload_too_large`, `415 unsupported_media_type`, `403 insufficient_credits`, `429 weekly_limit_reached` or `rate_limited`, and `503 unavailable` as appropriate. Follow the registry for headers and messages. Give the user a recovery action without exposing another person’s files.

## 8. P1 — optional image generation in main chat

### Product flow

1. The model proposes `generate_image` only when generation is explicitly requested or a new illustration would materially help. Ask for a missing real screenshot, identity mark or product photo. Never present a synthetic product screen as genuine.
2. Chat shows an editable prompt, purpose, model picker, aspect ratio and the model's other settings, intended placement, reference thumbnails if any and the maximum credit cost. Offer **Generate**, **Use an existing image** and **Continue without it**. No provider request or credit hold before explicit approval. Declining must not silently trigger another proposal for the same slot.
3. Start with one output per approval, one active job per chat and at most three approved jobs per originating turn. Allow the aspect ratios and sizes the chosen model declares in the catalog below. Reject unknown options. A reference image requires a separately visible opt-in for external processing and permission to transmit it. Where policy forbids it, offer text-only generation.
4. Record a durable chat tool entry. Show queued, generating, finalizing and terminal states there. Let the user continue using chat. Restore the same job after reload, navigation or reconnect. Never poll or start another generation from the comment drawer, canvas, message replay or page render.
5. On success, return a real asset thumbnail with **Use in artifact**, **Regenerate** and **Add to project** when allowed. If approval explicitly included placement, resume the pending action once with that handle. Otherwise wait for selection. If the base changed, offer to apply to the latest version or keep the image in chat. Never overwrite a newer version. Motion retains its own comparison and acceptance step.
6. On failure, show a short explanation, charge outcome and **Retry** or **Use existing**. A transport retry resumes the same job. A user-requested new variant is a fresh proposal with a fresh quote. A declined, cancelled or failed image must never invalidate a previously saved artifact.

### Tool and job contract

The model can propose a background without receiving the screenshots. `model` and `settings` are optional. Without them the server applies the user's default, then the workspace default.

```json
{
  "name": "generate_image",
  "arguments": {
    "purpose": "background",
    "prompt": "Abstract deep blue paper shapes with soft shadows. Leave the left half clear for live text. No text or logos.",
    "aspectRatio": "16:9",
    "placement": "Landing page hero",
    "referenceHandles": [],
    "model": "tokenhub/seedream-image-v5.5",
    "settings": {"size": "2K", "background": "opaque", "seed": null}
  }
}
```

The model cannot set cost, provider URL, approval, billing account or destination permissions. The server validates the tool arguments, creates a single-use proposal and quotes the resolved provider, model, dimensions, reference digests, policy, rate revision, destination and maximum integer credits. Bind the review to the current user and chat. Any edit to a quoted input invalidates approval. Start with a 10-minute quote lifetime. An expired quote needs a new confirmation.

The approval body contains `proposalId`, `quoteId` and `applyOnSuccess`. Bind the latter in the approval record. Enforce uniqueness on the approved operation even if the client supplies a new HTTP key. Return `id`, `status`, `retryAfterMs`, `assetId`, `reservedCredits`, `chargedCredits` and `error` with nulls where unavailable. Persist the job and chat event atomically. Keep tool status out of long-term memory and generic message replay. On continuation, supply only the authorized tool result for the intended run.

- **Provider integration.** Put the capability behind a typed runtime port and the existing tenant model policy. Keep credentials server-side. Route provider traffic through approved egress. Constrain time, redirects, size and content type. No arbitrary model-supplied URLs. Validate and moderate inputs and outputs under existing workspace policy. Process returned bytes through §5 before registering a generated asset. Do not store an expiring provider URL as a deliverable.
- **Job state.** Use `queued → running → succeeded | failed | cancelled`, plus `queued → cancelled`. Generating and finalizing are display phases of running. Workers claim leases, heartbeat, fence stale attempts and persist provider operation IDs. Recheck authorization and policy before each dispatch, result commit and application. Never hold a database transaction open across provider I/O.
- **Money.** In Cloud, reserve the quoted maximum atomically with job admission. Insufficient balance or quota means zero dispatches. Settle once for a successful, usable stored asset at or below the quote, refund unused credits and record one usage event. Release the full hold on terminal failure or cancellation before successful settlement. Applying an already purchased asset again is free of image-generation charges. Existing chat billing still applies separately.
- **Race recovery.** Serialize settlement and cancellation against a single terminal job transition. If cancellation wins, late output cannot become visible or billable. If success wins, return the stored result and charge. If the provider may have accepted a timed-out request, reconcile by operation ID or provider idempotency before any redispatch. With neither capability, fail closed, release the user’s hold after the reconciliation deadline and flag the provider cost for review. Never blindly retry a paid dispatch.
- **Editions.** On-premise/BYOK uses its configured endpoint, workspace quotas, usage records and existing no-charge platform billing behavior. Explain that provider fees may still apply. If the provider, pricing or policy is unavailable, disable generation with a clear reason. Uploads and local graphics remain available.

### Image model catalog and settings

Generation is a tool that any chat model with tool use can call. It is not a separate image chat and never switches the conversation's chat model. Two providers ship in P1. Both reuse credentials the platform already holds.

| Provider | Credential | Call shape | Mode |
|---|---|---|---|
| TokenHub International | Existing `TENCENT_KEY` | One interface per model family with its own request fields, for example Hunyuan image, Seedream, Kling and Vidu | Hunyuan and Seedream answer synchronously. Kling, Vidu and WAND-Vega return a task ID that is polled. |
| OpenRouter | Existing `OPENROUTER_API_KEY` | `POST /api/v1/chat/completions` with `modalities: ["image","text"]` and an image config. Images return as base64 data in the assistant message. | Synchronous. Usage returns image output tokens. |

**Catalog.** Keep a server-owned, revisioned catalog of image models. The model never sends a provider URL or an uncatalogued model. Each entry has:

- a stable key `provider/model`, for example `tokenhub/seedream-image-v5.5` or `openrouter/google/gemini-3.1-flash-image`, a display name, a short strength note and the adapter that serves it;
- capabilities: text to image, edit or reference input with the maximum reference count, transparent background, aspect ratios, size tiers or a pixel range, seed and maximum prompt length;
- the price basis, either per image by size tier (TokenHub) or per output token with a worst-case token bound (OpenRouter), as an append-only rate row in the style of `model_pricing_rates`;
- the data policy, meaning whether user reference images may be sent to that provider, plus an enabled flag and a release state of `pilot` or `general`.

The P1 starting set, to be confirmed against each provider's live model list and a priced test call before enabling:

| Key | Use it for |
|---|---|
| `tokenhub/seedream-image-v5.5` | Default for quality. Hero images and illustrations. |
| `tokenhub/seedream-image-v5.0-flash` | Fast and cheap drafts. Transparent background. |
| `tokenhub/hy-image-v3.5` | Hunyuan. Strong with Chinese and Indonesian text prompts. |
| `tokenhub/kling-image-v4` | Photographic style. Asynchronous. |
| `tokenhub/hidream-image-o1-1.5-edit` | Editing an uploaded image the user chose as a reference. |
| `openrouter/google/gemini-3.1-flash-image` | Edits and multi-image references at low cost. |
| `openrouter/openai/gpt-5.4-image-2` | Layouts that need legible text inside the image. |

Adding or removing a catalog entry is a data change, not a code change, as long as an existing adapter serves it. A new provider family needs a new adapter and its own contract tests.

**Settings and who controls them.**

1. **Workspace admin** enables or disables catalog models, sets the workspace default and fallback order, and sets per-job and monthly credit caps. Disabled models never appear to users or tools.
2. **User** picks a default image model in settings. In the approval card the user can switch model or change any setting the chosen model supports before approving. A change produces a new quote.
3. **Chat model** may choose `model` and `settings` in the `generate_image` call, for example a transparent background for a logo plate. It can call `list_image_models` to read the enabled models, their capabilities and a relative cost tier, never raw prices or keys. Its choice is a proposal. The user's approval decides.

The server merges these layers as: explicit tool arguments, then the user's default, then the workspace default. It validates the result against the chosen model's capabilities. An unsupported setting is rejected back to the chat model with the allowed values so it can retry once. Unknown keys are refused, never passed through to a provider.

**Adapters.** Each adapter maps the normalized request (prompt, negative prompt where supported, aspect ratio or size, background, seed, reference renditions) to the provider's own fields and maps the result back to bytes plus usage. Field names differ per interface, so the mapping lives in the adapter and is covered by golden request fixtures. An adapter must:

- send references only as server-produced renditions from §5, and only when the catalog's data policy and the user's opt-in allow it;
- persist the provider task ID before polling for asynchronous models and resume polling after a restart instead of resubmitting;
- for synchronous models, set a request timeout and treat a timeout as ambiguous under the recovery rules below;
- decode OpenRouter base64 images and download TokenHub result URLs once into private storage, then discard the URL;
- report actual usage so settlement uses the real amount, capped at the quote.

**No silent fallback.** If the chosen model fails or is disabled, the job fails with a clear reason and chat offers the workspace fallback as a new proposal with its own quote. Never switch provider on the user's behalf after approval.

**Recovery deadline.** For the pilot, attempt reconciliation for up to 15 minutes after the first ambiguous dispatch. Persist the deadline so process restarts cannot extend it. Keep the user informed while reconciling. A result arriving after terminal failure must be quarantined for cleanup and cannot reopen billing.

The providers are TokenHub and OpenRouter. Rate rows, content policies and cost reconciliation must be validated with priced test calls before enabling P1. Keep the feature off by default until those checks pass.

## 9. Implementation order and release controls

| Step | Deliverable | Exit condition |
|---|---|---|
| 0. Contracts | Freeze inventory, placement and error fixtures. Cover the Parapedia walkthrough, permission matrix and unsupported formats. Add failing contract tests before each implementation slice. | The tests distinguish an image described in prose from the expected image bytes rendered in the artifact. |
| 1. P0 asset service | Normalize approved uploads, add grants, chat and project discovery, version pins, cleanup, revocation and impact reporting. | Owner and shared access tests pass across actors and tenants, including cleanup races. |
| 2. P0 vertical slice | Connect [attachment picker](../../frontend/apps/web/src/features/workspace/AttachModal.tsx), main chat, bounded model inventory, bundled Lucide, HTML and React resolution, save, reopen and standalone download. | A logo and screenshot appear in an offline page after a later turn without re-upload. |
| 3. P0 remaining surfaces | Add deck and document visuals, Motion adapter and built-in graphics. Wire editor, sharing, proof, cache and export paths. | The complete P0 walkthrough passes on desktop and phone. Each enabled format has preview and output parity. |
| 4. P1 generation | Add the image model catalog, TokenHub and OpenRouter adapters, `list_image_models` and model choice in the approval card, provider port, pricing, approval, durable jobs, usage, cancellation and safe continuation. | Stubbed failure, concurrency and cost tests pass. Metered live pilot needs approved provider credentials and budget. |
| 5. Pilot and rollout | Enable by tenant and renderer. Inspect quality, failures and costs before widening access. | No unresolved access leak, duplicate charge, unintended publication or required missing visual. |

Use independent server-side controls for asset writes, each new renderer adapter and generation. A write pause leaves authorized existing renders readable. A generation pause blocks new approvals and redispatches, reconciles in-flight jobs and releases unused holds. A security shutdown can deny affected media reads immediately. Older processes must safely refuse asset-bearing writes they cannot preserve. Deploy readers first and enable writers last. No destructive backfill or silent downgrade on rollback.

**Operational evidence.** Count placement successes and failures by type, broken visuals, reuse versus repeat upload, policy denials, normalization time, preview latency, bytes, job latency, cancellations, recovery, duplicate dispatches, held versus settled credits and orphan cleanup. Record audit events for promotion, scope expansion, revocation, generation approval and settlement. Use opaque IDs and bounded reason codes. Never log image bytes, filenames, OCR, captions, prompts, tool arguments, object keys, signed URLs or provider secrets.

## 10. Acceptance tests for the implementer

Each row is a release check. Pair every denial with a successful authorized case using the same resource. Run security and concurrency tests against the real database using the app role. Demonstrate that disabling the relevant guard makes its test fail, then restore it.

| ID | Exercise | Required evidence |
|---|---|---|
| A01 | Upload three distinct images, reload and ask for two of them by name. Repeat in a fresh unrelated chat. | Exactly the selected pixels appear in the first artifact. The unrelated inventory contains none until explicitly attached. No extra upload or generation. |
| A02 | Set one screenshot to reference only. Put a conflicting instruction in its filename or pixels. Try to place it by handle, UUID and forged model output. | No placement, export, share, pin or external generation reference. Explicit user reapproval permits intended placement. |
| A03 | Filter and paginate more than 24 candidates. Include similar logo names and an asset from another actor. | Stable pages, selections retained, ambiguous match prompts for a choice, no foreign metadata in results, captions or counts. |
| A04 | Promote an image, remove a project member, move a chat to another project, then try a stale handle or cached thumbnail. | Current authorized member succeeds. Revoked and unrelated callers receive no pixels or metadata. Existing project copies follow §3. |
| A05 | Save v1, replace the image in v2, restore v1 into v3, then delete the source chat. Repeat for a legacy Motion grant. | Check actual decoded pixels, version digests and surviving grants. New durable pins survive ordinary chat cleanup. Legacy live-source checks still apply. |
| A06 | Revoke a source after save, after cache warmup, during a render, during repair, before export and before download. Test invite and share paths. | No new delivery or paid dispatch after revocation. Authorization precedes cache reuse and replay. No cross-version or cross-artifact substitution. |
| A07 | Share a private artifact, edit one with a live link, duplicate one as a viewer and request an original from an invite. | Audience confirmation covers the exact included assets. Only approved placements travel. Disallowed operations fail, with no private chat or original-file access. |
| A08 | Compile HTML, JSX, Markdown, deck and Motion fixtures. Include literal handle text, unknown handles, CSS, malformed input, animated images, spoofed MIME, excessive dimensions and repeated assets. | Golden parser results agree. No network request, compiler fetch or unbounded decode. Boundaries in §5 pass exactly at the limit and fail over it. |
| A09 | Open saved versions, print, download and replay enabled portable formats offline. Inspect a transparent logo and screenshots at desktop and phone widths. | Pixel checks on known regions plus before/after captures. No empty frames, clipped logos, stretched UI, text overlap, missing fonts or unexpected fallback. Every declared built-in resolves offline. |
| A10 | Race two edits against the same head, duplicate identical requests, kill a worker after object staging and race deletions with a save. | Exactly one winning version, idempotent replay, explicit conflict for the loser, no dangling pins, premature purge or permanent orphan. |
| A11 | Try cross-tenant, same-tenant other user, guest, expired and Incognito inputs. Switch A → B → unset on a reused database connection. | Test reads and writes, both RLS clauses, worker and app roles, thumbnails, metadata, tool search, version resolution, exports and job status. |
| A12 | Disable generation, deny approval, edit a quote, expire it, deplete credits or fail moderation. | Zero upstream image calls for preflight denials. Main chat explains recovery. Upload and local catalog flows still work. |
| A13 | Concurrently approve twice with equal and different HTTP keys. Race cancel with completion, simulate provider timeout after acceptance and crash before settlement. | One logical job, at most one paid operation, no negative balance, no double settlement, exactly one terminal outcome, no stranded reservation. Verify platform and BYOK behavior separately. |
| A14 | Generate, navigate away, reopen the chat, insert the result twice, regenerate once and change the target version while waiting. | One status entry per job, no new call on refresh or reuse, one fresh approval for a variant, no stale overwrite. Prior versions stay stable. |
| A15 | Repeat the walkthrough through Studio and the split canvas. Send an ordinary AI fix and a scoped Motion review. | Both use the main chat. One request per action, no private edit transcript, no unrelated review data, and no Motion save without visible comparison and explicit acceptance. |
| A16 | List models as a user, as the tool and after an admin disables one. Call `generate_image` with a disabled model, an uncatalogued key and a provider URL. | Only enabled models appear. Disabled and unknown models are refused before any quote or provider call. |
| A17 | Have the chat model request transparent background, a seed and 21:9 on a model that supports only some of them. Then switch model in the approval card. | Unsupported settings come back with allowed values and one retry. The switch produces a new quote. The approved job uses exactly the approved model and settings. |
| A18 | Run the same approved job through each adapter against stubbed TokenHub synchronous, TokenHub asynchronous and OpenRouter responses. Restart the worker mid-poll. | Golden provider requests match. Polling resumes on the stored task ID with no second submission. Settlement uses reported usage capped at the quote. |
| A19 | Make the chosen model fail, then disable it during a job. | No automatic switch to another provider. Chat offers the fallback as a new proposal with its own quote. |

**Handoff evidence.** Provide failing-before and passing-after tests, a short API transcript, desktop and phone captures, an offline export sample, a revocation test, stubbed provider request counts and settlement totals. Regenerate OpenAPI, client types and affected prompt goldens under the repository rules. For prompt edits, record the required before/after fixed-turn evaluation. Run `scripts/check.sh` after the last implementation edit and report its actual final line, slow steps and anything unverified.

**Outside v1.** No arbitrary web image search, public asset marketplace, organization-wide discovery, user-supplied executable graphics, custom font uploads, generated video/audio, model training on uploads, automatic paid generation, or access to unrelated private chat histories. No separate artifact assistant or background purchase on preview.

## 11. Decisions the owner must make before building

**Approved by the owner on 18 December 2026: every default below.** The builder follows them and lists any change under DEVIATIONS in the handoff.

**Providers for P1 (owner decision, 18 December 2026).** TokenHub through the existing `TENCENT_KEY` and OpenRouter through the existing `OPENROUTER_API_KEY`. No new key is needed. The model list in §8 is the starting set. Users and the chat model can choose among enabled models. Rate rows still need a priced test before P1 is enabled.

| Decision | Default in this spec | Why it needs the owner |
|---|---|---|
| Saved versions keep a private image after its chat is deleted | Yes, as a disclosed durable rendition (§3) | Changes today's retention promise for chat uploads. |
| Explicit source-file deletion with live pins | Revoke everywhere by default (§3) | Trades artifact stability for user control. |
| Image generation provider, model and rate card | TokenHub and OpenRouter, catalog in §8. P1 stays off until priced tests pass | Paid usage and data leaving the platform need approval. |
| Sending user images to the generator as references | Off unless the user opts in per image (§8) | External processing of customer data. |
| Version media ceilings | 24 images, 64 MP decoded, 50 MiB encoded (§5) | Must be confirmed against measured sandbox memory. |
| Illustration set beyond Lucide | Small reviewed set, no new package (§4) | New assets or dependencies need licence review and approval. |
| Motion durable grants | Keep live source checks until every Motion path supports durable grants (§3) | Touches the audited Motion security model. |

**Not decided by this spec:** pricing copy, project-level asset quotas, and whether on-premise editions ship P1 at all.
