# Motion Prism

**Decision proposal for RantAI Agents · 16 December 2026**

[Try the interactive launch film](mockups/prism-motion.html) · [Read the engineering specification](../specs/prism-motion.md)

## The decision

Build **Motion** as the eighth Prism kind. A user asks for a short film in chat, gets an editable composition in the existing Prism canvas, and can point at the exact thing they want changed. Reviewers discuss the cut. An editor chooses which threads the agent may act on, compares the result at the same moment and accepts a new version. A saved cut can be rendered as MP4.

Start with short, designed product launches. The first release supports animated typography, product artwork, logos, charts made of shapes, and an optional uploaded audio track. The first milestone is a working review loop on a seeded film. Prove that loop before building a general timeline editor.

**North star** — A reviewer can ask “Keep this upright while it lands” without describing where the can is, copying a timestamp or finding a layer name. A creator can apply that change without losing the orange’s motion, another reviewer’s discussion or the approved end card.

## Try the proposal in two minutes

The [HTML example](mockups/prism-motion.html) opens on a fictional 12-second Sola launch film. Play it, then click the can. Its pin uses coordinates on the product, so the pin follows the can as it moves. The numbered circles under the film seek to comments. The same workflow works from **Comment** with a keyboard.

1. Choose Maya’s timestamp at **0:02.40** and read Jon’s reply. Reply again if the proposed change needs discussion. No comment is selected by default.
2. Choose **Range** on Jon’s note to loop **0:05.30–0:07.10**. Click the loop control to leave the range. Click the moving slice, choose **Time range**, set the end, and post a note.
3. Check only Maya’s first note and press **Preview edits**. Toggle **Before** and **After**. The can stands upright in the first shot. The orange continues to spin. The last two shots retain their previous settings.
4. **Discard** to keep discussing, or **Accept as v2**. Acceptance resolves the selected notes in the demo. Switch back to **v1** to see the original. The download control saves a local JSON record of decisions.

This is a standalone interaction prototype. It uses deterministic Canvas graphics and four preset edits. The three sample threads have suggested edits. A new thread needs a manual choice. The demo uses one tab’s memory, a silent clip, scene-level changes and a local JSON download. It makes no network requests. Production adds authenticated collaboration, real agent proposals, render jobs and MP4 delivery. Reloading the demo clears its state.

## Why this workflow

| Reference | Evidence | Decision for Prism |
|---|---|---|
| [Claude Motion](https://support.claude.com/en/articles/17454997-get-started-with-claude-motion) | Short code-based animations can be prompted, edited directly or through chat, shared and exported to MP4. | Keep creation and revisions in the conversation. The film opens next to the source chat. |
| [Claude artifact comments](https://support.claude.com/en/articles/17457950-use-artifacts-with-a-keyboard-or-screen-reader) | Its deck and design instructions describe targeting a comment in the artifact panel. | Make object selection available by keyboard. Time ranges and moving pins are our proposals. The Motion guide does not establish these behaviors. |
| [Frame.io review](https://help.frame.io/en/articles/9105251-commenting-on-your-media) | Reviewers can jump to a frame and play an in/out range. | Use a filmstrip, frame stepping, range markers and bounded playback. |
| [HyperFrames Player](https://github.com/heygen-com/hyperframes/blob/main/docs/packages/player.mdx), [composition contract](https://github.com/heygen-com/hyperframes/blob/main/packages/core/docs/core.md) and [Producer](https://github.com/heygen-com/hyperframes/blob/main/docs/packages/producer.mdx) | HTML compositions can be sought, animated with a finite timeline, captured and encoded. | Evaluate Player and Producer behind one versioned adapter. RantAI owns the editable scene data, review identities, access and version history. |

**The differentiator is the review decision.** A moving pin carries an object, moment, range and version. The editor sees which regions a proposed edit changes and can loop the two cuts at the same position. Unselected comments stay out of the model request. Approval and sharing are separate actions.

## A launch from start to finish

A marketing lead drops a transparent pack shot and a logo into chat, chooses a design system and asks for “A 12-second Sola launch film for the product page. Keep it bright, show the flavor, finish on the pack.” Defaults are a 16:9 canvas, 30 fps and no sound. If a required pack shot is missing, offer an illustrated placeholder clearly labeled for review or request the asset. Never invent a claim about the product.

| Moment | What the viewer sees | What the reviewer can do |
|---|---|---|
| 0–4 s · Reveal | A tilted can settles into frame with the opening line. | Pin the label. The composer captures frame 72 and the can’s local point. |
| 4–8 s · Citrus | A cut orange moves across the product. | Extend the note from frame 159 to exclusive end 213. Repeat the segment to judge speed. |
| 8–12 s · End card | The product holds beside the closing line. | Request a 10% larger can in this shot. Leave that thread unchecked while reviewing the first edit. |

The agent first proposes a small storyboard showing shot lengths, copy, referenced files and uncertain facts. **Create draft** builds v1. For an explicit one-shot instruction the agent can build the draft immediately and show the storyboard alongside it. The creator can retitle, replace an asset, edit text, retime a shot or choose a different easing preset. Each saved change has an undo path through immutable versions. A real export always names the saved version and excludes review marks.

## Release scope

| Area | First usable release | Later, after evidence of demand |
|---|---|---|
| Creation | Chat and Motion template, 3–60 s at 30 fps, 16:9, 9:16 and 1:1, branded type, shapes, raster artwork and approved SVG | Footage trim, narrated sequences, captions from audio, more frame rates and aspect variants |
| Review | Point or frame, single-shot range, click-to-seek, loop, replies, resolve/reopen, version-aware pins, accessible target list | Freehand annotations, cross-shot ranges, comparisons with multiple reviewers on one live playhead |
| Editing | Copy, position, scale, rotation, opacity, easing and timing, checked threads only, revision preview, reject or accept | Keyframe graph editor, reusable nested sequences, variable-driven batch production |
| Delivery | Silent or one licensed audio bed, private 720p proof and 1080p MP4, authorized download and existing version-pinned sharing | Additional codecs, 4K, transparent output, publishing connectors |

Raw third-party HTML, plugins, unsandboxed models, arbitrary package installs, voice cloning and generated live-action footage are outside this release. They need separate product and execution policies. A selectable object in a photograph means the imported image layer. Tracking an arbitrary object within flattened video requires a different capability.

## Product behavior to protect

- **Review first.** Posting, replying and resolving never call a model. The owner or an editor chooses one to eight threads and sees the exact context going to the agent. A recipient with comment-only access cannot run a revision or incur render charges.
- **Confidence in the target.** A click freezes the presented frame. If selection is ambiguous, show the visible layers under the pointer. Only a reliable match follows a layer into a new version. Preserve a link to the original frame when it cannot follow.
- **Small, inspectable changes.** Default scope is the selected object and shot. Broader changes such as retiming later scenes must be disclosed before approval. The old version remains playable during generation, validation and export.
- **Stay in the workspace.** Reuse Prism’s header, drawer, version picker, permissions, quick edit and sharing. Give the film most of the space. On phones, put review below the film and keep the playhead reachable while composing.
- **Separate video from review.** A public film cannot reveal discussions. A personal reviewer invite applies only to the specified version. Review pins, controls and avatars never appear in an export.

## Build sequence and decisions

This is a planning estimate for one web engineer, one backend engineer and shared design/QA support. Durations count engineering days, with overlap explicitly allowed. Re-estimate after the playback and rendering spike. There is no release date commitment.

| Milestone | Lead and estimate | Work and exit condition |
|---|---|---|
| 0 · Prove the renderer | Web + backend, 3–5 days | Pin a candidate HyperFrames build. Compile the Sola fixture in a network-isolated environment. Compare seeks, hit targets, skipped frames, fonts and encoded output on 360 frames. Record CPU seconds, memory peak, temporary bytes and wall time. Proceed only if frame and sandbox tests pass. |
| 1 · Save and play | Backend + web, 5–8 days | Add the kind, typed source, immutable manifest, generated client, player bridge, gallery poster and version picker. Open v1 from chat and restore it after reload. Exercise all existing kinds and partial streamed answers. |
| 2 · Review | Web + backend, 5–7 days | Deliver frame, object and range anchors, invite enforcement, thread controls, accessibility and re-anchoring. Run a two-person owner/reviewer trial with an actual invite. A reviewer can pin and discuss without edit access. |
| 3 · Revise | Agent + web, 5–8 days | Add storyboard generation, scoped edit plans, direct overrides, synchronized comparison and atomic acceptance. Prove that another edit, a stale note or an unrelated thread cannot slip into the saved revision. |
| 4 · Deliver | Backend, 5–8 days, may overlap 2–3 | Run isolated, cancelable MP4 jobs with quotas, private delivery, audio alignment and progress. Verify repeated clicks and worker retries produce one logical export. |
| 5 · Pilot | Design + QA, 3–5 days | Exercise three brands, phone/desktop, low bandwidth and keyboard-only review. Enable per tenant. Watch the success criteria below before expanding. |

**Spike decision.** Choose the pinned HyperFrames stack only after checking dependency licenses, offline packaging, frame determinism, memory and cost per rendered second. If interactive playback cannot match saved frames, use a rendered video proof with per-frame object transforms and exact stills for paused review. Keep the same anchors and edit contract. If isolation or export cannot pass, keep Motion disabled outside the spike.

## Pilot scorecard

These are initial targets. Establish baselines with five creators and five reviewers using the same three-shot task, then validate latency and reliability on a larger pilot.

- At least 9 of 10 participants pin the right object and send a note in 15 seconds from the visible frame without entering a timestamp. Record the failed step and whether the participant used the keyboard.
- At least 9 of 10 can discuss, choose one of three threads and correctly predict what will be sent. A single unselected thread in the agent context blocks launch.
- Every accepted edit can be compared, attributed to thread IDs and reopened on its original version. Any wrong-version write, automatic resolution on failure or leaked private comment blocks launch.
- On the reference device and render pool, meet the seek, comparison and rendering budgets in the [specification](../specs/prism-motion.md#acceptance-and-release). Record cold and warm runs separately. Set tenant quotas using measured costs.
- Collect counts and latency for readiness, seek completion, thread posting, preview, acceptance, conflicts, re-pinning and export. Exclude message text, image content, prompts and signed URLs from analytics.

Roll out in order to staff, opted-in workspaces and general availability. Separate flags control creation, agent proposals and exports. If a renderer breaks, stop new jobs, keep existing approved video proofs and comments readable and drain or cancel the affected jobs. Re-enable after replaying the failing fixture against the pinned build.
