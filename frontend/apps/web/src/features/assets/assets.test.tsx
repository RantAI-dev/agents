// Reusable images: picking with a use, confirm-token approvals, and every list state.
import { describe, expect, test } from "bun:test";
import type { AssetDto, PrismVersionAssetDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { type SeenRequest, errorEnvelope, json, mockApi } from "../../lib/testing";
import { AssetsUsedPanel, pinMeta } from "../prisms/AssetsUsed";
import { AttachModal } from "../workspace/AttachModal";
import { EMPTY_CATALOG } from "../workspace/chatContext";
import { contextFields } from "../workspace/chatTurn";
import { AssetConfirmDialog } from "./AssetApprovalDialog";
import { AssetChips } from "./AssetChips";
import { createApprovalFlow } from "./approvalFlow";
import { assetSelectionsOf, createAssetBrowser, pickOf } from "./assetBrowser";
import { approvalLines, assetMeta, defaultUse, placementLabel } from "./assetCopy";

const CHAT = "0193f0a0-0000-7000-8000-0000000000c1";
const PROJECT = "0193f0a0-0000-7000-8000-0000000000d1";
const T = "2026-12-18T08:30:00.000Z";

const asset = (n: number, over: Partial<AssetDto> = {}): AssetDto => ({
  id: `0193f0a0-0000-7000-8000-${String(n).padStart(12, "0")}`,
  label: `Image ${n}`,
  role: "screenshot",
  origin: "chat",
  status: "ready",
  width: 1440,
  height: 900,
  allowedUse: "place",
  thumbnailUrl: `/v1/assets/${n}/thumbnail`,
  createdAt: T,
  updatedAt: T,
  ...over,
});

const settle = async () => {
  for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0));
};

function manualTimers() {
  const queue = new Map<number, () => void>();
  let next = 1;
  return {
    setTimer: (run: () => void) => {
      const id = next++;
      queue.set(id, run);
      return id;
    },
    clearTimer: (id: unknown) => void queue.delete(id as number),
    async fire() {
      const due = [...queue.values()];
      queue.clear();
      for (const run of due) run();
      await settle();
    },
  };
}

const approvalBody = (token: string, expiresAt = "2099-01-01T00:00:00.000Z", pins = 2) => ({
  action: "asset.revoke",
  confirmToken: token,
  expiresAt,
  audience: { kind: "asset", projects: [] },
  impact: { versionPins: pins, chatBindings: 1, projectBindings: 0, affectedPrisms: 1 },
  affectedArtifacts: {
    count: 1,
    prisms: [{ prismId: "p-1", title: "Launch deck", versions: [2, 3], latestVersion: 3 }],
  },
});
const approval409 = (token: string, expiresAt?: string, pins?: number) =>
  errorEnvelope(409, "approval_required", "Confirm.", approvalBody(token, expiresAt, pins));

describe("asset picker", () => {
  test("a pick starts with the chat's recorded use and becomes one selection", () => {
    const logo = asset(1, { role: "logo" });
    const style = asset(2, { allowedUse: "reference_only" });
    const picks = [pickOf(logo, defaultUse(logo)), pickOf(style, defaultUse(style))];
    expect(picks.map((p) => p.use)).toEqual(["place", "reference_only"]);
    expect(assetSelectionsOf([...picks, ...picks.slice(0, 1)])).toEqual([
      { assetId: logo.id, use: "place" },
      { assetId: style.id, use: "reference_only" },
    ]);
  });

  test("selections travel on the message and never from Incognito", () => {
    const assetSelections = [{ assetId: "a-1", use: "reference_only" }];
    const base = { chatId: CHAT, text: "Make a deck", model: "auto" };
    expect(contextFields({ ...base, incognito: false, assetSelections }).assetSelections).toEqual(
      assetSelections,
    );
    expect(contextFields({ ...base, incognito: true, assetSelections })).not.toHaveProperty(
      "assetSelections",
    );
    expect(contextFields({ ...base, incognito: false, assetSelections: [] })).not.toHaveProperty(
      "assetSelections",
    );
  });

  test("pages by cursor, skips repeats and searches after a pause", async () => {
    const pages: Record<string, unknown> = {
      first: { data: [asset(3), asset(2)], nextCursor: "c-2" },
      second: { data: [asset(2), asset(1)], nextCursor: null },
      search: { data: [asset(9, { label: "HR dashboard" })], nextCursor: null },
    };
    const { api, seen } = mockApi((r) => {
      if (r.path.includes("q=hr")) return json(pages.search);
      return json(r.path.includes("cursor=c-2") ? pages.second : pages.first);
    });
    const timers = manualTimers();
    const b = createAssetBrowser({
      api,
      scope: { kind: "chat", id: CHAT },
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    });
    b.start();
    await settle();
    expect(b.get().items.map((a) => a.label)).toEqual(["Image 3", "Image 2"]);
    await b.loadMore();
    expect(b.get().items.map((a) => a.label)).toEqual(["Image 3", "Image 2", "Image 1"]);
    expect(b.get().nextCursor).toBeNull();
    b.search("h");
    b.search(" hr ");
    expect(seen.filter((r) => r.path.includes("q="))).toHaveLength(0);
    await timers.fire();
    expect(seen.filter((r) => r.path.includes("q="))).toHaveLength(1);
    expect(seen.at(-1)?.path).toBe(`/v1/chats/${CHAT}/assets?q=hr&limit=24`);
    expect(b.get().items.map((a) => a.label)).toEqual(["HR dashboard"]);
  });

  test("an older answer never replaces a newer search", async () => {
    const gates: Array<(r: Response) => void> = [];
    const { api } = mockApi(() => new Promise<Response>((resolve) => gates.push(resolve)));
    const timers = manualTimers();
    const b = createAssetBrowser({
      api,
      scope: { kind: "project", id: PROJECT },
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    });
    b.start();
    await settle();
    b.search("logo");
    await timers.fire();
    gates[1]?.(json({ data: [asset(7, { label: "Logo" })], nextCursor: null }));
    await settle();
    gates[0]?.(json({ data: [asset(1)], nextCursor: null }));
    await settle();
    expect(b.get().items.map((a) => a.label)).toEqual(["Logo"]);
  });

  test("denied, missing and failed lists say what happened", async () => {
    const run = async (res: Response) => {
      const b = createAssetBrowser({
        api: mockApi(() => res).api,
        scope: { kind: "project", id: PROJECT },
      });
      b.start();
      await settle();
      return b.get();
    };
    expect((await run(errorEnvelope(403, "permission_denied", "No."))).blocked).toBe("denied");
    expect((await run(errorEnvelope(404, "not_found", "No."))).blocked).toBe("missing");
    const failed = await run(errorEnvelope(500, "internal", "boom"));
    expect(failed.blocked).toBeNull();
    expect(failed.error).toBe("Couldn’t load images.");
  });

  test("the Assets tab opens on its loading state, with copy for no chat and Incognito", () => {
    const { api } = mockApi(() => json({ data: [], nextCursor: null }));
    const modal = (props: { chatId: string | null; incognito?: boolean }) =>
      renderToStaticMarkup(
        <AttachModal
          open
          onClose={() => 0}
          incognito={props.incognito ?? false}
          catalog={EMPTY_CATALOG}
          loading={false}
          initialTab="assets"
          files={[]}
          prismIds={[]}
          kbIds={[]}
          onAttach={() => 0}
          assetApi={api}
          chatId={props.chatId}
          project={{ id: PROJECT, name: "Parapedia", canEdit: true }}
        />,
      );
    const open = modal({ chatId: CHAT });
    expect(open).toContain('aria-selected="true" class="attach__tab">Assets');
    expect(open).toContain("This chat");
    expect(open).toContain("Parapedia");
    expect(open).toContain("Loading images…");
    expect(open).toContain(
      'aria-label="Search images by name or role" placeholder="Search images"',
    );
    expect(modal({ chatId: null, incognito: true })).toContain(
      "Saved images are off in Incognito.",
    );
    const noApi = renderToStaticMarkup(
      <AttachModal
        open
        onClose={() => 0}
        incognito={false}
        catalog={EMPTY_CATALOG}
        loading={false}
        files={[]}
        prismIds={[]}
        kbIds={[]}
        onAttach={() => 0}
      />,
    );
    expect(noApi).not.toContain(">Assets");
  });

  test("picked images show their use and can switch it by keyboard", () => {
    const { api } = mockApi(() => json({}));
    const html = renderToStaticMarkup(
      <AssetChips
        api={api}
        picks={[
          { id: "a-1", label: "Logo", thumbnailUrl: "/v1/assets/a-1/thumbnail", use: "place" },
          { id: "a-2", label: "Moodboard", thumbnailUrl: null, use: "reference_only" },
        ]}
        onChange={() => 0}
      />,
    );
    expect(html).toContain('aria-label="Logo: Use in artifact. Switch to Reference only"');
    expect(html).toContain('aria-label="Moodboard: Reference only. Switch to Use in artifact"');
    expect(html).toContain('/v1/assets/a-1/thumbnail" alt=""');
    expect(html).toContain('aria-label="Remove Logo"');
    expect(renderToStaticMarkup(<AssetChips api={api} picks={[]} onChange={() => 0} />)).toBe("");
  });

  test("meta says when an image is still processing or failed", () => {
    expect(assetMeta(asset(1, { role: "logo", width: 640, height: 160 }))).toBe("Logo · 640 × 160");
    expect(assetMeta(asset(1, { status: "pending" }))).toBe("Processing…");
    expect(assetMeta(asset(1, { status: "failed" }))).toBe("Couldn’t be processed");
  });
});

function revokeServer(replies: Array<() => Response>) {
  return mockApi(() => (replies.shift() ?? (() => new Response(null, { status: 204 })))());
}

function flowFor(api: ReturnType<typeof mockApi>["api"], now = () => Date.parse(T)) {
  let n = 0;
  return createApprovalFlow<void>({
    send: (token) => api.revokeAsset("asset-1", token),
    newKey: () => `key-${++n}`,
    now,
  });
}

const revokes = (seen: SeenRequest[]) =>
  seen.filter((r) => r.path.endsWith("/revoke")).map((r) => r.body);

describe("confirm-token approvals", () => {
  test("409 shows the impact, and only the click sends its token", async () => {
    const { api, seen } = revokeServer([() => approval409("tok-1")]);
    const flow = flowFor(api);
    flow.start();
    await settle();
    expect(flow.get().phase).toBe("review");
    expect(flow.get().approval?.versionPins).toBe(2);
    expect(revokes(seen)).toEqual([{}]);
    await flow.confirm();
    expect(flow.get().phase).toBe("done");
    expect(revokes(seen)).toEqual([{}, { confirmToken: "tok-1" }]);
  });

  test("project removal reads the impact and sends its token only on click", async () => {
    const { api, seen } = revokeServer([() => approval409("remove-1")]);
    const flow = createApprovalFlow<void>({
      send: (token) => api.removeProjectAsset(PROJECT, "asset-1", token),
      newKey: () => "key-remove",
      now: () => Date.parse(T),
    });
    flow.start();
    await settle();
    expect(flow.get().phase).toBe("review");
    expect(flow.get().approval?.confirmToken).toBe("remove-1");
    const removes = () =>
      seen
        .filter((r) => r.method === "DELETE" && r.path.endsWith("/assets/asset-1"))
        .map((r) => r.body);
    expect(removes()).toEqual([{}]);
    await flow.confirm();
    expect(flow.get().phase).toBe("done");
    expect(removes()).toEqual([{}, { confirmToken: "remove-1" }]);
  });

  test("a changed impact comes back with a fresh token and waits for another click", async () => {
    const { api, seen } = revokeServer([
      () => approval409("tok-1"),
      () => approval409("tok-2", undefined, 5),
    ]);
    const flow = flowFor(api);
    flow.start();
    await settle();
    await flow.confirm();
    expect(flow.get().phase).toBe("review");
    expect(flow.get().notice).toBe("changed");
    expect(flow.get().approval?.confirmToken).toBe("tok-2");
    expect(flow.get().approval?.versionPins).toBe(5);
    expect(revokes(seen)).toHaveLength(2);
    await flow.confirm();
    expect(revokes(seen).at(-1)).toEqual({ confirmToken: "tok-2" });
    expect(flow.get().phase).toBe("done");
  });

  test("an expired token is never sent: the impact is read again first", async () => {
    let clock = Date.parse(T);
    const soon = new Date(clock + 300_000).toISOString();
    const { api, seen } = revokeServer([
      () => approval409("tok-old", soon),
      () => approval409("tok-new"),
    ]);
    const flow = flowFor(api, () => clock);
    flow.start();
    await settle();
    clock += 301_000;
    expect(flow.expired()).toBe(true);
    await flow.confirm();
    expect(revokes(seen)).toEqual([{}, {}]);
    expect(flow.get().phase).toBe("review");
    expect(flow.get().notice).toBe("expired");
    expect(flow.get().approval?.confirmToken).toBe("tok-new");
    await flow.confirm();
    expect(revokes(seen).at(-1)).toEqual({ confirmToken: "tok-new" });
  });

  test("a server-side expiry also refreshes without losing the dialog", async () => {
    let clock = Date.parse(T);
    const soon = new Date(clock + 1_000).toISOString();
    const { api } = revokeServer([() => approval409("tok-1", soon), () => approval409("tok-2")]);
    const flow = flowFor(api, () => clock);
    flow.start();
    await settle();
    // The click lands just before expiry; the server saw it just after.
    const sent = flow.confirm();
    clock += 2_000;
    await sent;
    expect(flow.get().phase).toBe("review");
    expect(flow.get().notice).toBe("expired");
  });

  test("a dropped connection keeps the dialog and retries with the same key", async () => {
    let calls = 0;
    const keys: string[] = [];
    const { api } = mockApi((r) => {
      calls += 1;
      keys.push(r.headers.get("Idempotency-Key") ?? "");
      if (calls === 1) return approval409("tok-1");
      if (calls === 2) throw new TypeError("offline");
      return json({ id: "copy" }, 201);
    });
    let n = 0;
    const flow = createApprovalFlow({
      send: (token, key) =>
        api.promoteAssetToProject(PROJECT, { assetId: "a-1", confirmToken: token }, key),
      newKey: () => `key-${++n}`,
    });
    flow.start();
    await settle();
    await flow.confirm();
    expect(flow.get().phase).toBe("review");
    expect(flow.get().error).toBeTruthy();
    await flow.confirm();
    expect(flow.get().phase).toBe("done");
    expect(keys).toEqual(["key-1", "key-2", "key-2"]);
  });

  test("no permission ends the flow with a plain reason", async () => {
    const { api } = revokeServer([() => errorEnvelope(403, "permission_denied", "No.")]);
    const flow = createApprovalFlow<void>({
      send: (token) => api.revokeAsset("asset-1", token),
      copy: { forbidden: "Only the uploader or an admin can revoke it." },
    });
    flow.start();
    await settle();
    expect(flow.get()).toMatchObject({
      phase: "failed",
      failure: "forbidden",
      error: "Only the uploader or an admin can revoke it.",
    });
  });

  test("cancel drops a late answer", async () => {
    let release: (r: Response) => void = () => 0;
    const { api } = mockApi(
      () =>
        new Promise<Response>((resolve) => {
          release = resolve;
        }),
    );
    const flow = flowFor(api);
    flow.start();
    flow.cancel();
    release(approval409("tok-1"));
    await settle();
    expect(flow.get().phase).toBe("idle");
  });

  test("the impact reads as plain sentences", () => {
    const body = approvalBody("t");
    const parsed = {
      action: "asset.revoke",
      confirmToken: "t",
      expiresAt: body.expiresAt,
      projectGrants: null,
      chatBindings: 1,
      projectBindings: 0,
      versionPins: 2,
      projects: [],
      artifactCount: 1,
      artifacts: body.affectedArtifacts.prisms,
    };
    expect(approvalLines("revoke", parsed)).toEqual([
      "It stops loading everywhere right away and is queued for deletion.",
      "1 artifact (2 saved versions) will show it as unavailable.",
      "It disappears from 1 chat.",
      "Copies people already downloaded can’t be recalled.",
    ]);
    expect(approvalLines("remove", parsed, "Parapedia")[0]).toBe(
      "It stops loading from this project right away and is queued for deletion.",
    );
    expect(
      approvalLines("promote", { ...parsed, projectGrants: 3, artifactCount: 0 }, "Parapedia")[0],
    ).toBe("Everyone with access to “Parapedia” can see this image and use it in their work.");
    expect(approvalLines("promote", { ...parsed, projectGrants: 0 })[1]).toBe(
      "Right now only the project owner has access.",
    );
    const html = renderToStaticMarkup(
      <AssetConfirmDialog
        open
        title="Revoke “Logo” everywhere?"
        lines={approvalLines("revoke", parsed)}
        artifacts={parsed.artifacts}
        artifactCount={1}
        notice="That confirmation expired, so we checked again. Review and confirm."
        confirmLabel="Revoke everywhere"
        busyLabel="Revoking…"
        danger
        onConfirm={() => 0}
        onClose={() => 0}
      />,
    );
    expect(html).toContain("Launch deck");
    expect(html).toContain("v2, v3");
    expect(html).toContain("rai-btn--danger");
    expect(html).toContain("That confirmation expired");
  });
});

const pin = (over: Partial<PrismVersionAssetDto> = {}): PrismVersionAssetDto => ({
  handle: "asset:a1",
  assetId: "a-1",
  label: "Parapedia logo",
  role: "logo",
  origin: "chat",
  mimeType: "image/png",
  width: 640,
  height: 160,
  digest: "d",
  allowedUse: "place",
  placement: { label: "Hero" },
  isAvailable: true,
  ...over,
});

describe("assets used", () => {
  const { api } = mockApi(() => json({ data: [], nextCursor: null }));
  const panel = (initial: Parameters<typeof AssetsUsedPanel>[0]["initial"], canEdit = true) =>
    renderToStaticMarkup(
      <AssetsUsedPanel api={api} prismId="p-1" version={3} canEdit={canEdit} initial={initial} />,
    );

  test("lists pins with thumbnail, placement and origin", () => {
    const html = panel({
      kind: "ready",
      items: [
        pin(),
        pin({
          handle: "asset:a2",
          assetId: null,
          label: "Old screenshot",
          isAvailable: false,
          placement: {},
        }),
        pin({ handle: "asset:a3", label: "Moodboard", allowedUse: "reference_only" }),
      ],
    });
    expect(html).toContain("Assets used <span>v3</span>");
    expect(html).toContain("Parapedia logo");
    expect(html).toContain("Logo · Hero · This chat");
    expect(html).toContain("/v1/assets/a-1/thumbnail");
    expect(html).toContain("Unavailable. Access was removed");
    expect(html).toContain("Reference only");
    expect(html.match(/Revoke…/g)).toHaveLength(2);
    expect(panel({ kind: "ready", items: [pin()] }, false)).not.toContain("Revoke…");
  });

  test("empty, error and no-access states", () => {
    expect(panel({ kind: "ready", items: [] })).toContain(
      "This version doesn’t use any uploaded images.",
    );
    const failed = panel({ kind: "error", message: "Couldn’t load the images.", retry: true });
    expect(failed).toContain('role="alert"');
    expect(failed).toContain("Try again");
    expect(panel({ kind: "error", message: "No access.", retry: false })).not.toContain(
      "Try again",
    );
    expect(panel({ kind: "loading" })).toContain("Loading images…");
  });

  test("placement names come from the pin when the server recorded one", () => {
    expect(placementLabel({ slot: "Slide 3" })).toBe("Slide 3");
    expect(placementLabel({})).toBeNull();
    expect(placementLabel(null)).toBeNull();
    expect(pinMeta(pin({ placement: {}, origin: "project" }))).toBe("Logo · Project");
  });
});
