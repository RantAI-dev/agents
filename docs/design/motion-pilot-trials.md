# Motion pilot trials

Milestone 6, web half. Record of the browser pass, the §9 scorecard to fill during the staff
pilot, and the device-trial protocol. Spec: [`prism-motion.md`](../specs/prism-motion.md) §9.

## 1. Browser pass

Setup: dev API on `127.0.0.1:8080`, Vite on `5180`, demo prism
`01a27ea1-2329-76fd-853a-a91b33a6ead4`, Playwright 1.65 with Chromium, reduced motion on.
Phone widths (320, 390) ran with touch and mobile emulation. The agent proposal used by
compare was mocked (POST 202, GET a ready proposal, DELETE 204); everything else hit the API.
The runner rewrote `Origin` to `http://127.0.0.1:5173` because the dev CSRF allowlist does not
include port 5180. All comments created by the pass were deleted afterwards.

Tasks: play, pause, pin a comment (keyboard seek, then a click on the film), reply, open
compare and discard, open the Export tab. Focus was checked after closing compare, the comment
drawer and the share popover.

| Width | Theme | Play | Pause | Pin | Reply | Compare | Export | Focus after close |
|---:|---|---|---|---|---|---|---|---|
| 320 | light | ok | ok | ok | ok | ok | ok | ok |
| 320 | dark | ok | ok | ok | ok | ok | ok | ok |
| 390 | light | ok | ok | ok | ok | ok | ok | ok |
| 390 | dark | ok | ok | ok | ok | ok | ok | ok |
| 728 | light | ok | ok | ok | ok | ok | ok | ok |
| 728 | dark | ok | ok | ok | ok | ok | ok | ok |
| 1280 | light | ok | ok | ok | ok | ok | ok | ok |
| 1280 | dark | ok | ok | ok | ok | ok | ok | ok |

Results are from the final run, after the fixes below.

Found and fixed:

| Issue | Where | Fix commit |
|---|---|---|
| Entering compare crashed the engine ("null pointer passed to rust") under React StrictMode: the geometry was disposed by the double effect but kept by `useMemo` | all widths | `c8f6846` |
| Focus fell to `<body>` after closing compare and after closing the comment drawer | all widths | `c8f6846` |
| Share popover clipped on the left: its max width ignored the app rail | 320 | `0c3a3d2` |
| Version picker in the comment drawer cut to a chevron (320) or "Latest ver…" (1280) | 320, 1280 | `0c3a3d2` |
| Film centred in a 78vh stage, pushing the controls below the fold | ≤ 780 | `0c3a3d2` |
| Studio top bar wrapped the close button onto its own row | 320 | `0c3a3d2` |

Seen, not fixed here:

- The app-shell icon rail (60 px) stays visible at phone widths. Outside this change.
- The Ask agent panel can take up to half the viewport above the film on phones. It scrolls.
- The "720p proof" segment in the Export tab wraps to two lines at 320.
- Pin markers at 0:00.50 and 0:01.13 overlap at 390.
- The invite review page was not part of the pass: it needs a live invite token. Its paused
  state is covered by `inviteReview.test.tsx`.

## 2. Scorecard

Measured values come from `GET /v1/admin/motion/scorecard`, which aggregates the samples the
web client posts to `POST /v1/telemetry/motion` (metrics `first_preview`, `warm_seek`,
`live_frame`, `pin_visible`, `comment_ack`, `compare_toggle`, split by `desktop` and `phone`).
The route is staff-only: `MOTION_SCORECARD_STAFF` is a comma-separated list of user UUIDs that
may read the platform-wide aggregates; unset or empty allows nobody, and any other authenticated
caller gets `404`. Export, download size and correctness rows come from the render worker and
server checks, not from client telemetry.

| Check | Pilot gate | Metric | Measured desktop | Measured phone | Pass |
|---|---|---|---|---|---|
| First usable preview, assets cached | p95 ≤ 2 s desktop, ≤ 4 s phone, incl. WebAssembly and fonts | `first_preview` | | | |
| Warm seek to exact frame | p95 ≤ 120 ms desktop, ≤ 250 ms phone, 100 nonsequential seeks | `warm_seek` | | | |
| Live playback frame at 1280 × 720 | p95 ≤ 25 ms, ≤ 1% of frames over 33.3 ms | `live_frame` | | | |
| Visible pin after local selection | p95 ≤ 100 ms after confirmed pause | `pin_visible` | | | |
| Durable comment acknowledgement | p95 ≤ 750 ms, 100 ms RTT, 10 concurrent reviewers | `comment_ack` | | | |
| Toggle preloaded Before / After | p95 ≤ 200 ms at the same shot-local frame | `compare_toggle` | | | |
| 12-second 1080p export | warm p95 ≤ 90 s excl. queue over 20 runs, peak RSS ≤ 6 GiB | render worker | | n/a | |
| WebAssembly download | engine `.wasm` ≤ 3 MiB compressed, fonts excluded | build output | | n/a | |
| Correctness | zero wrong-cut writes, unchecked threads sent, unauthorized reads, duplicate charges | server checks | | n/a | |

## 3. Staff device trial

Devices: the §9 desktop reference device and the midrange reference phone. One staff member
per device, signed in to the seeded pilot project, network unshaped unless noted.

Procedure:

1. Record device, OS, browser and version. Clear the site cache, then open the prism once to
   warm assets.
2. Reload and time from navigation to the first exact frame.
3. Play the film to the end, then pause.
4. Seek to ten scattered points with the timeline; note any frame that looks wrong.
5. Pause on a layer, select it and pin a comment. Time from selection to the visible pin.
6. Post the comment; time from Post to "Comment posted".
7. Reply to it.
8. Select the note for the agent, preview edits, toggle Before / After five times, discard.
9. Open Share, switch to Export, start a 720p proof, download it when ready.
10. Repeat steps 3 to 7 by keyboard only (desktop) or touch only (phone).
11. Delete the comments created.

Task timings are wall-clock, by hand. Client telemetry records the same metrics; compare the
two in the scorecard review.

| Device | OS | Browser | First frame (s) | Pin (ms) | Comment ack (ms) | Toggle (ms) | Proof export (s) | Playback smooth (y/n) | Issues |
|---|---|---|---|---|---|---|---|---|---|
| Desktop reference | | | | | | | | | |
| Midrange phone | | | | | | | | | |

## 4. Open items

- **Live playback misses its budget in headless runs.** The E09 table in
  [`motion-engine-spike.md`](motion-engine-spike.md) shows engine p95 of 592–821 ms and
  live p95 of 70–82 ms with the fast path (715 ms on WebKit, where it stayed off) against the
  25 ms gate, all headless without a GPU canvas. Re-measure
  on both reference devices with `scripts/motion-bench.sh` before the scorecard's live row is
  judged.
- The `/v1/me` `motion` switches and the telemetry route are coded against the contract and
  mocked in tests; they were not exercised against a backend that serves them.
