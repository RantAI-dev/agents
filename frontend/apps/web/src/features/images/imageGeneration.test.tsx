// Image generation in main chat: nothing is generated without a click on the shown price, one
// click is one job, and a reload only reads the job back.
import { describe, expect, test } from "bun:test";
import type { ChatDetailDto, ImageModelDto, ImageProposalDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { type SeenRequest, errorEnvelope, json, mockApi } from "../../lib/testing";
import { ChatThreadView } from "../workspace/ChatThreadView";
import { threadFromDetail } from "../workspace/chatThread";
import type { ImageGenerationHandlers } from "./ImageGenerationCard";
import { JobBody } from "./ImageJobStatus";
import { imageAssetActions } from "./assetActions";
import { capFromText, imageAdminWrites, moveInFallback } from "./imageAdmin";
import { indexImageCards } from "./imageThread";
import { watchImageJob } from "./jobWatch";
import { createProposalController } from "./proposalController";
import { pickerOptions } from "./proposalModel";

const CHAT = "0193f0a0-0000-7000-8000-0000000000c1";
const PROPOSAL = "0193f0a0-0000-7000-8000-0000000000a1";
const JOB = "0193f0a0-0000-7000-8000-0000000000e1";
const T = "2026-12-18T08:30:00.000Z";
const LATER = "2099-01-01T00:00:00.000Z";

const proposal = (over: Partial<ImageProposalDto> = {}): ImageProposalDto => ({
  proposalId: PROPOSAL,
  quoteId: "q-1",
  quoteExpiresAt: LATER,
  prompt: "Deep blue paper shapes. No text.",
  purpose: "background",
  placement: "Landing page hero",
  aspectRatio: "16:9",
  model: "tokenhub/seedream-image-v5.5",
  settings: { size: "2K" },
  maxCredits: 40,
  status: "proposed",
  ...over,
});

const caps = {
  aspectRatios: ["16:9", "1:1"],
  sizeTiers: ["1K", "2K"],
  maxPromptLength: 2000,
  maxReferences: 0,
  supportsNegativePrompt: false,
  supportsReferenceInput: false,
  supportsSeed: true,
  supportsTextToImage: true,
  supportsTransparentBackground: false,
};
const model = (key: string, displayName: string): ImageModelDto => ({
  key,
  displayName,
  strengthNote: "Hero images.",
  costTier: "medium",
  isDefault: false,
  releaseState: "pilot",
  capabilities: caps,
});
const MODELS = [model("tokenhub/seedream-image-v5.5", "Seedream 5.5")];

const job = (status: string, over: Record<string, unknown> = {}) => ({
  id: JOB,
  proposalId: PROPOSAL,
  status,
  phase: status === "queued" ? "queued" : status === "running" ? "generating" : "done",
  retryAfterMs: status === "queued" || status === "running" ? 1000 : null,
  assetId: null,
  assetThumbnailUrl: null,
  reservedCredits: 40,
  chargedCredits: null,
  error: null,
  ...over,
});

/** Timers the test fires by hand, so a debounce or a poll runs exactly when the test says. */
function manualTimers() {
  let next = 1;
  const queue = new Map<number, () => void>();
  return {
    setTimer: (run: () => void) => {
      const id = next++;
      queue.set(id, run);
      return id;
    },
    clearTimer: (id: unknown) => void queue.delete(id as number),
    pending: () => queue.size,
    async fire() {
      const due = [...queue.entries()];
      queue.clear();
      for (const [, run] of due) run();
      await settle();
    },
  };
}

const settle = async () => {
  for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0));
};

const isApproval = (r: SeenRequest) => r.method === "POST" && r.path.endsWith("/image-generations");
const isRequote = (r: SeenRequest) => r.path.endsWith("/quotes");
const isDecline = (r: SeenRequest) => r.method === "POST" && r.path.endsWith("/decline");

function quoteServer(extra?: (r: SeenRequest) => Response | undefined) {
  let n = 1;
  return mockApi((r) => {
    const own = extra?.(r);
    if (own) return own;
    if (isRequote(r)) {
      n += 1;
      const body = r.body as Record<string, unknown>;
      return json({ quoteId: `q-${n}`, maxCredits: 40 + n, expiresAt: LATER, ...body });
    }
    if (isApproval(r)) return json(job("queued"), 202);
    if (isDecline(r)) return json(proposal({ status: "declined" }));
    return json({}, 404);
  });
}

function controllerFor(api: ReturnType<typeof mockApi>["api"], timers = manualTimers()) {
  let keys = 0;
  const controller = createProposalController({
    api,
    chatId: CHAT,
    proposal: proposal(),
    models: () => MODELS,
    newKey: () => `key-${++keys}`,
    setTimer: timers.setTimer,
    clearTimer: timers.clearTimer,
  });
  return { controller, timers };
}

describe("image proposal approval", () => {
  test("no_request_before_approval", async () => {
    const { api, seen } = quoteServer();
    const { controller, timers } = controllerFor(api);
    const handlers: ImageGenerationHandlers = { api, chatId: CHAT, ask: () => {} };
    const thread = threadFromDetail(detail([toolRow(PROPOSAL, { imageProposal: proposal() })]));
    const html = renderToStaticMarkup(
      <ChatThreadView thread={thread} imageGeneration={handlers} />,
    );
    expect(html).toContain("Image for Landing page hero");
    expect(html).toContain("Generate");
    expect(controller.canApprove()).toBe(true);
    await timers.fire();
    await settle();
    expect(seen).toEqual([]);
    controller.dispose();
  });

  test("double_click_sends_one_approval_with_one_key", async () => {
    const { api, seen } = quoteServer();
    const { controller } = controllerFor(api);
    const first = controller.approve();
    const second = controller.approve();
    await Promise.all([first, second]);
    await controller.approve();
    const approvals = seen.filter(isApproval);
    expect(approvals).toHaveLength(1);
    expect(approvals[0]?.headers.get("Idempotency-Key")).toBe("key-1");
    expect(approvals[0]?.body).toEqual({
      proposalId: PROPOSAL,
      quoteId: "q-1",
      applyOnSuccess: false,
    });
    expect(controller.get().job?.id).toBe(JOB);
  });

  test("a_retried_approval_reuses_its_key", async () => {
    let calls = 0;
    const { api, seen } = quoteServer((r) =>
      isApproval(r) && ++calls === 1 ? errorEnvelope(503, "unavailable", "Try again.") : undefined,
    );
    const { controller } = controllerFor(api);
    await controller.approve();
    expect(controller.get().approveError).not.toBeNull();
    await controller.approve();
    const keys = seen.filter(isApproval).map((r) => r.headers.get("Idempotency-Key"));
    expect(keys).toEqual(["key-1", "key-1"]);
  });

  test("editing_requotes_and_a_stale_quote_is_never_approved", async () => {
    const { api, seen } = quoteServer();
    const { controller, timers } = controllerFor(api);
    controller.edit({ prompt: "Deep green paper shapes. No text." });
    expect(controller.canApprove()).toBe(false);
    await controller.approve();
    expect(seen.filter(isApproval)).toHaveLength(0);

    await timers.fire();
    const requotes = seen.filter(isRequote);
    expect(requotes).toHaveLength(1);
    expect(requotes[0]?.path).toBe(`/v1/image-generation-proposals/${PROPOSAL}/quotes`);
    expect(requotes[0]?.body).toMatchObject({ prompt: "Deep green paper shapes. No text." });
    expect(controller.get().quote.quoteId).toBe("q-2");
    expect(controller.canApprove()).toBe(true);

    controller.edit({ aspectRatio: "1:1" });
    await timers.fire();
    const keys = seen.filter(isRequote).map((r) => r.headers.get("Idempotency-Key"));
    expect(new Set(keys).size).toBe(2);

    await controller.approve();
    const approvals = seen.filter(isApproval);
    expect(approvals).toHaveLength(1);
    expect(approvals[0]?.body).toMatchObject({ quoteId: "q-3" });
  });

  test("reverting_an_edit_keeps_the_shown_quote_without_a_request", async () => {
    const { api, seen } = quoteServer();
    const { controller, timers } = controllerFor(api);
    controller.edit({ prompt: "Something else" });
    controller.edit({ prompt: proposal().prompt });
    expect(timers.pending()).toBe(0);
    expect(controller.canApprove()).toBe(true);
    expect(seen).toEqual([]);
  });

  test("a_superseded_quote_is_repriced_and_waits_for_a_fresh_click", async () => {
    let approvals = 0;
    const { api, seen } = quoteServer((r) =>
      isApproval(r) && ++approvals === 1
        ? errorEnvelope(409, "conflict", "Quote superseded.", { reason: "quote_superseded" })
        : undefined,
    );
    const { controller } = controllerFor(api);
    await controller.approve();
    await settle();
    expect(seen.filter(isRequote)).toHaveLength(1);
    expect(controller.get().priceChanged).toBe(true);
    expect(controller.get().job).toBeNull();
    expect(seen.filter(isApproval)).toHaveLength(1);
    await controller.approve();
    const sent = seen.filter(isApproval);
    expect(sent).toHaveLength(2);
    expect(sent[1]?.body).toMatchObject({ quoteId: "q-2" });
    expect(sent[1]?.headers.get("Idempotency-Key")).not.toBe(
      sent[0]?.headers.get("Idempotency-Key"),
    );
  });

  test("an_expired_quote_is_not_approved", async () => {
    const { api, seen } = quoteServer();
    const controller = createProposalController({
      api,
      chatId: CHAT,
      proposal: proposal({ quoteExpiresAt: "2020-01-01T00:00:00.000Z" }),
      models: () => MODELS,
    });
    await controller.approve();
    expect(seen).toEqual([]);
  });
});

describe("image proposal decline", () => {
  test("decline_sends_one_request_on_a_double_click", async () => {
    const { api, seen } = quoteServer();
    const { controller } = controllerFor(api);
    const results = await Promise.all([controller.decline("skip"), controller.decline("skip")]);
    expect(await controller.decline("skip")).toBe(false);
    const declines = seen.filter(isDecline);
    expect(declines).toHaveLength(1);
    expect(declines[0]?.path).toBe(`/v1/image-generation-proposals/${PROPOSAL}/decline`);
    expect(declines[0]?.headers.get("Idempotency-Key")).toBe("key-1");
    expect(declines[0]?.body).toEqual({ reason: "skip" });
    // Only the click the server recorded sends the follow-up chat message.
    expect(results.filter(Boolean)).toHaveLength(1);
    expect(controller.get().declined).toBe(true);
    expect(controller.canApprove()).toBe(false);
    await controller.approve();
    expect(seen.filter(isApproval)).toHaveLength(0);
  });

  test("a_retried_decline_reuses_its_key", async () => {
    let calls = 0;
    const { api, seen } = quoteServer((r) =>
      isDecline(r) && ++calls === 1 ? errorEnvelope(503, "unavailable", "Try again.") : undefined,
    );
    const { controller } = controllerFor(api);
    expect(await controller.decline("use_existing")).toBe(false);
    expect(controller.get().declineError).not.toBeNull();
    expect(await controller.decline("use_existing")).toBe(true);
    const sent = seen.filter(isDecline);
    expect(sent.map((r) => r.headers.get("Idempotency-Key"))).toEqual(["key-1", "key-1"]);
    expect(sent.map((r) => r.body)).toEqual([
      { reason: "use_existing" },
      { reason: "use_existing" },
    ]);
  });

  test("an_approval_refused_as_declined_shows_the_card_declined", async () => {
    const { api } = quoteServer((r) =>
      isApproval(r)
        ? errorEnvelope(409, "conflict", "Declined.", { reason: "proposal_declined" })
        : undefined,
    );
    const { controller } = controllerFor(api);
    await controller.approve();
    expect(controller.get().declined).toBe(true);
    expect(controller.canDecline()).toBe(false);
  });

  test("a_reloaded_declined_proposal_never_offers_generate", async () => {
    const { api, seen } = quoteServer();
    const thread = threadFromDetail(
      detail([toolRow(PROPOSAL, { imageProposal: proposal({ status: "declined" }) })]),
    );
    const html = renderToStaticMarkup(
      <ChatThreadView thread={thread} imageGeneration={{ api, chatId: CHAT, ask: () => {} }} />,
    );
    expect(html).toContain("Declined. Nothing was generated.");
    expect(html).not.toContain(">Generate<");
    expect(html).not.toContain("Continue without it");
    const controller = createProposalController({
      api,
      chatId: CHAT,
      proposal: proposal({ status: "declined" }),
      models: () => MODELS,
    });
    expect(controller.get().declined).toBe(true);
    expect(controller.canApprove()).toBe(false);
    await controller.approve();
    await controller.decline("skip");
    expect(seen).toEqual([]);
  });
});

describe("image job polling", () => {
  test("polling_stops_at_a_terminal_state", async () => {
    const replies = [job("running"), job("running"), job("succeeded", { assetId: "a-1" })];
    const { api, seen } = mockApi(() => json(replies.shift() ?? job("succeeded")));
    const timers = manualTimers();
    const statuses: string[] = [];
    watchImageJob({
      api,
      jobId: JOB,
      onJob: (j) => statuses.push(j.status),
      onError: () => {},
      ...timers,
    });
    await settle();
    await timers.fire();
    await timers.fire();
    expect(statuses).toEqual(["running", "running", "succeeded"]);
    expect(timers.pending()).toBe(0);
    expect(seen.every((r) => r.method === "GET" && r.path === `/v1/image-generations/${JOB}`)).toBe(
      true,
    );
  });

  test("polling_stops_on_unmount", async () => {
    const { api, seen } = mockApi(() => json(job("running")));
    const timers = manualTimers();
    const stop = watchImageJob({ api, jobId: JOB, onJob: () => {}, onError: () => {}, ...timers });
    await settle();
    expect(seen).toHaveLength(1);
    stop();
    expect(timers.pending()).toBe(0);
    await timers.fire();
    expect(seen).toHaveLength(1);
  });

  test("an_approved_job_waits_its_retry_after_before_the_first_read", async () => {
    const { api, seen } = mockApi(() => json(job("succeeded")));
    const timers = manualTimers();
    watchImageJob({
      api,
      jobId: JOB,
      initial: job("queued"),
      onJob: () => {},
      onError: () => {},
      ...timers,
    });
    await settle();
    expect(seen).toHaveLength(0);
    await timers.fire();
    expect(seen).toHaveLength(1);
  });
});

describe("reload", () => {
  test("a_reload_restores_the_job_without_starting_one", async () => {
    const thread = threadFromDetail(
      detail([
        toolRow(PROPOSAL, { imageProposal: proposal({ status: "approved" }) }),
        toolRow(JOB, {
          imageGenerationJobId: JOB,
          imageProposalId: PROPOSAL,
          imageProposal: proposal({ status: "approved" }),
        }),
      ]),
    );
    const cards = indexImageCards(thread.messages);
    const [proposalMsg, jobMsg] = thread.messages;
    expect(proposalMsg && cards.forTool(proposalMsg)).toMatchObject({ jobId: JOB });
    expect(jobMsg && cards.forTool(jobMsg)).toBeNull();

    const { api, seen } = mockApi(() => json(job("running")));
    const html = renderToStaticMarkup(
      <ChatThreadView thread={thread} imageGeneration={{ api, chatId: CHAT, ask: () => {} }} />,
    );
    expect(html).toContain("Checking on your image");
    expect(html).not.toContain(">Generate<");

    const timers = manualTimers();
    const stop = watchImageJob({ api, jobId: JOB, onJob: () => {}, onError: () => {}, ...timers });
    await settle();
    await timers.fire();
    stop();
    expect(seen.length).toBeGreaterThan(0);
    expect(seen.every((r) => r.method === "GET")).toBe(true);
  });
});

describe("admin catalog", () => {
  const SETTINGS = "/v1/admin/image-generation/settings";
  const MODEL_ROUTE = "/v1/admin/image-models/";

  function adminServer(enabled = new Set<string>()) {
    const all = [
      model("tokenhub/seedream-image-v5.5", "Seedream 5.5"),
      model("tokenhub/hy-image-v3.5", "Hunyuan 3.5"),
    ];
    return mockApi((r) => {
      if (r.method === "PUT" && r.path.startsWith(MODEL_ROUTE)) {
        const key = r.path.slice(MODEL_ROUTE.length);
        const body = r.body as { isEnabled?: boolean; isDefault?: boolean };
        if (body.isEnabled === true) enabled.add(key);
        if (body.isEnabled === false) enabled.delete(key);
        return json({ key, isEnabled: enabled.has(key), isDefault: body.isDefault ?? false });
      }
      if (r.path === SETTINGS)
        return json({
          perJobCreditCap: null,
          monthlyCreditCap: null,
          defaultSettings: {},
          fallbackOrder: [],
          ...(r.body as object),
        });
      if (r.path === "/v1/image-models")
        return json({ data: all.filter((m) => enabled.has(m.key)) });
      return json({}, 404);
    });
  }

  test("an_admin_toggle_hides_a_model_from_the_picker", async () => {
    const { api } = adminServer(
      new Set(["tokenhub/seedream-image-v5.5", "tokenhub/hy-image-v3.5"]),
    );
    const before = pickerOptions((await api.listImageModels()).data).map((o) => o.value);
    expect(before).toContain("tokenhub/hy-image-v3.5");
    await imageAdminWrites(api).setEnabled("tokenhub/hy-image-v3.5", false);
    const after = pickerOptions((await api.listImageModels()).data);
    expect(after.map((o) => o.value)).toEqual(["tokenhub/seedream-image-v5.5"]);
    expect(after[0]?.hint).toBe("Medium cost · Hero images.");
  });

  test("a_cleared_cap_sends_null", async () => {
    const { api, seen } = adminServer();
    expect(capFromText("")).toBeNull();
    expect(capFromText(" 1,500 ")).toBe(1500);
    const saved = await imageAdminWrites(api).setCap("perJobCreditCap", capFromText(""));
    expect(saved.perJobCreditCap).toBeNull();
    expect(seen.map((r) => [r.method, r.path, r.body])).toEqual([
      ["PUT", SETTINGS, { perJobCreditCap: null }],
    ]);
  });

  test("caps_and_fallback_never_go_to_a_model_key", async () => {
    const { api, seen } = adminServer(new Set(["tokenhub/seedream-image-v5.5"]));
    const writes = imageAdminWrites(api);
    const keys = ["tokenhub/seedream-image-v5.5", "tokenhub/hy-image-v3.5"];
    await writes.setEnabled("tokenhub/hy-image-v3.5", true);
    await writes.setDefault("tokenhub/seedream-image-v5.5");
    await writes.setCap("perJobCreditCap", 200);
    await writes.setCap("monthlyCreditCap", null);
    await writes.setFallback(moveInFallback([], "tokenhub/hy-image-v3.5", 1, keys));
    await writes.setFallback(
      moveInFallback(["tokenhub/hy-image-v3.5"], "tokenhub/hy-image-v3.5", null, keys),
    );

    const toModels = seen.filter((r) => r.path.startsWith(MODEL_ROUTE));
    expect(toModels.map((r) => r.body)).toEqual([{ isEnabled: true }, { isDefault: true }]);
    expect(seen.filter((r) => r.path === SETTINGS).map((r) => r.body)).toEqual([
      { perJobCreditCap: 200 },
      { monthlyCreditCap: null },
      { fallbackOrder: ["tokenhub/hy-image-v3.5"] },
      { fallbackOrder: null },
    ]);
  });

  test("fallback_moves_keep_only_enabled_keys_in_order", () => {
    const on = ["a", "b", "c"];
    expect(moveInFallback(["a", "b"], "c", 1, on)).toEqual(["c", "a", "b"]);
    expect(moveInFallback(["a", "b", "c"], "a", 3, on)).toEqual(["b", "c", "a"]);
    expect(moveInFallback(["a", "gone", "b"], "b", null, on)).toEqual(["a"]);
  });
});

type Row = ChatDetailDto["messages"][number];

function toolRow(id: string, over: Partial<Row>): Row {
  return {
    id,
    seq: 0,
    role: "tool",
    content: "Image generation proposed; awaiting approval",
    createdAt: T,
    excludeFromMemory: true,
    ...over,
  } as Row;
}

function detail(rows: Row[]): ChatDetailDto {
  return {
    session: {
      id: CHAT,
      title: "Hero",
      isIncognito: false,
      routingMode: "auto",
      createdAt: T,
      updatedAt: T,
    },
    messages: rows.map((r, i) => ({ ...r, seq: i + 1 })),
  } as ChatDetailDto;
}

describe("generated image asset actions", () => {
  const done = job("succeeded", { assetId: "a-1", assetThumbnailUrl: "/out" });
  const project = { id: "p-1", name: "Parapedia", canEdit: true };
  const reason = (ctx: Parameters<typeof imageAssetActions>[1]) =>
    imageAssetActions(done as never, ctx).find((a) => a.id === "project");

  test("add_to_project_needs_a_project_edit_access_and_a_library_asset", () => {
    expect(reason({ project: null, inLibrary: true })?.reason).toContain("into a project");
    expect(reason({ project: { ...project, canEdit: false }, inLibrary: true })?.reason).toContain(
      "edit access",
    );
    expect(reason({ project, inLibrary: null })?.available).toBe(false);
    expect(reason({ project, inLibrary: false })?.reason).toContain("isn’t in the asset library");
    expect(reason({ project, inLibrary: true })).toMatchObject({ available: true, reason: "" });
    const use = imageAssetActions(done as never, { project, inLibrary: true })[0];
    expect(use).toMatchObject({ id: "use", available: false });
  });

  test("a_finished_card_names_why_each_action_is_off", () => {
    const { api } = mockApi(() => json({}));
    const view = { job: done as never, error: null, cancelling: false, cancel() {}, retry() {} };
    const html = renderToStaticMarkup(
      <JobBody view={view} api={api} prompt="Blue shapes" project={null} />,
    );
    expect(html).toMatch(/aria-disabled="true"[^>]*>Use in artifact</);
    expect(html).toMatch(/aria-disabled="true"[^>]*>Add to project</);
    expect(html).toContain("Artifacts can’t take a generated image directly yet.");
    expect(html).toContain("Move this chat into a project to share the image there.");
  });
});
