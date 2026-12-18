// Image generation in main chat: nothing is generated without a click on the shown price, one
// click is one job, and a reload only reads the job back.
import { describe, expect, test } from "bun:test";
import type { ChatDetailDto, ImageModelDto, ImageProposalDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { type SeenRequest, errorEnvelope, json, mockApi } from "../../lib/testing";
import { ChatThreadView } from "../workspace/ChatThreadView";
import { threadFromDetail } from "../workspace/chatThread";
import type { ImageGenerationHandlers } from "./ImageGenerationCard";
import { setImageModelEnabled } from "./ImageModelsCard";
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
  test("an_admin_toggle_hides_a_model_from_the_picker", async () => {
    const enabled = new Set(["tokenhub/seedream-image-v5.5", "tokenhub/hy-image-v3.5"]);
    const all = [
      model("tokenhub/seedream-image-v5.5", "Seedream 5.5"),
      model("tokenhub/hy-image-v3.5", "Hunyuan 3.5"),
    ];
    const { api } = mockApi((r) => {
      if (r.method === "PUT" && r.path.startsWith("/v1/admin/image-models/")) {
        const key = r.path.slice("/v1/admin/image-models/".length);
        if ((r.body as { isEnabled: boolean }).isEnabled) enabled.add(key);
        else enabled.delete(key);
        return json({ key, isEnabled: enabled.has(key), isDefault: false, defaultSettings: {} });
      }
      if (r.path === "/v1/image-models")
        return json({ data: all.filter((m) => enabled.has(m.key)) });
      return json({}, 404);
    });
    const before = pickerOptions((await api.listImageModels()).data).map((o) => o.value);
    expect(before).toContain("tokenhub/hy-image-v3.5");
    await setImageModelEnabled(api, "tokenhub/hy-image-v3.5", false);
    const after = pickerOptions((await api.listImageModels()).data);
    expect(after.map((o) => o.value)).toEqual(["tokenhub/seedream-image-v5.5"]);
    expect(after[0]?.hint).toBe("Medium cost · Hero images.");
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
