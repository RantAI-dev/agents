import { describe, expect, test } from "bun:test";
import {
  createRantaiApi,
  decodeChatFrame,
  imageModelPath,
  isImageJobTerminal,
  proposalSettledReason,
  staleQuoteReason,
} from "./index";

interface Seen {
  url: string;
  method: string;
  idempotencyKey: string | null;
  body: unknown;
}

function mock(respond: (req: Request) => Response) {
  const seen: Seen[] = [];
  const api = createRantaiApi({
    baseUrl: "https://app.example.test",
    includeCredentials: true,
    fetch: async (input, init) => {
      const req = input instanceof Request ? input : new Request(String(input), init);
      const text = await req.clone().text();
      seen.push({
        url: req.url,
        method: req.method,
        idempotencyKey: req.headers.get("Idempotency-Key"),
        body: text ? JSON.parse(text) : null,
      });
      return respond(req);
    },
  });
  return { api, seen };
}

const json = (value: unknown, status = 200) =>
  new Response(JSON.stringify(value), {
    status,
    headers: { "Content-Type": "application/json" },
  });

const JOB = {
  id: "0193f0a0-0000-7000-8000-000000000001",
  status: "queued",
  retryAfterMs: 1000,
  assetId: null,
  reservedCredits: 40,
  chargedCredits: null,
  error: null,
};

describe("image generation client", () => {
  test("approval_sends_its_idempotency_key_and_exact_body", async () => {
    const { api, seen } = mock(() => json(JOB, 202));
    const body = {
      proposalId: "0193f0a0-0000-7000-8000-0000000000a1",
      quoteId: "0193f0a0-0000-7000-8000-0000000000b1",
      applyOnSuccess: false,
    };
    const job = await api.createImageGeneration("chat-1", body, "approval-key-1");
    expect(job.status).toBe("queued");
    expect(seen).toEqual([
      {
        url: "https://app.example.test/v1/chats/chat-1/image-generations",
        method: "POST",
        idempotencyKey: "approval-key-1",
        body,
      },
    ]);
  });

  test("job_read_and_cancel_hit_the_job_routes", async () => {
    const { api, seen } = mock(() => json(JOB));
    await api.getImageGeneration(JOB.id);
    await api.cancelImageGeneration(JOB.id);
    expect(seen.map((s) => `${s.method} ${s.url}`)).toEqual([
      `GET https://app.example.test/v1/image-generations/${JOB.id}`,
      `POST https://app.example.test/v1/image-generations/${JOB.id}/cancel`,
    ]);
  });

  test("admin_update_keeps_catalog_key_slashes_as_path_segments", async () => {
    const { api, seen } = mock(() =>
      json({
        key: "openrouter/google/gemini-3.1-flash-image",
        isEnabled: false,
        isDefault: false,
      }),
    );
    await api.updateAdminImageModel("openrouter/google/gemini-3.1-flash-image", {
      isEnabled: false,
    });
    expect(seen[0]?.method).toBe("PUT");
    expect(seen[0]?.url).toBe(
      "https://app.example.test/v1/admin/image-models/openrouter/google/gemini-3.1-flash-image",
    );
    expect(seen[0]?.body).toEqual({ isEnabled: false });
    expect(imageModelPath("a b/c?d")).toBe("/v1/admin/image-models/a%20b/c%3Fd");
  });

  test("decline_sends_its_key_and_reason_to_the_proposal_decline_route", async () => {
    const { api, seen } = mock(() => json({ proposalId: "p-1", status: "declined" }));
    const res = await api.declineImageGeneration("p-1", "use_existing", "decline-key-1");
    expect(res.status).toBe("declined");
    expect(seen).toEqual([
      {
        url: "https://app.example.test/v1/image-generation-proposals/p-1/decline",
        method: "POST",
        idempotencyKey: "decline-key-1",
        body: { reason: "use_existing" },
      },
    ]);
  });

  test("proposal_settled_reason_reads_only_a_409_with_a_known_reason", async () => {
    const reply = (status: number, reason: string) =>
      mock(() =>
        json(
          { error: { code: "conflict", message: "x", requestId: "r", details: { reason } } },
          status,
        ),
      ).api.declineImageGeneration("p", "skip", "k");
    const reasonOf = (p: Promise<unknown>) => p.then(() => "ok", proposalSettledReason);
    expect(await reasonOf(reply(409, "proposal_approved"))).toBe("proposal_approved");
    expect(await reasonOf(reply(409, "proposal_declined"))).toBe("proposal_declined");
    expect(await reasonOf(reply(409, "quote_expired"))).toBeNull();
    expect(await reasonOf(reply(400, "proposal_approved"))).toBeNull();
  });

  test("workspace_settings_use_their_route_and_keep_explicit_nulls", async () => {
    const settings = {
      perJobCreditCap: null,
      monthlyCreditCap: 5000,
      defaultSettings: {},
      fallbackOrder: ["tokenhub/hy-image-v3.5"],
    };
    const { api, seen } = mock(() => json(settings));
    expect(await api.getAdminImageSettings()).toEqual(settings);
    await api.updateAdminImageSettings({ perJobCreditCap: null });
    await api.updateAdminImageSettings({ fallbackOrder: null });
    expect(seen.map((s) => [s.method, s.url, s.body])).toEqual([
      ["GET", "https://app.example.test/v1/admin/image-generation/settings", null],
      [
        "PUT",
        "https://app.example.test/v1/admin/image-generation/settings",
        { perJobCreditCap: null },
      ],
      [
        "PUT",
        "https://app.example.test/v1/admin/image-generation/settings",
        { fallbackOrder: null },
      ],
    ]);
  });

  test("default_image_model_can_be_set_and_cleared", async () => {
    const { api, seen } = mock((req) =>
      json({ defaultImageModel: req.method === "GET" ? null : "tokenhub/hy-image-v3.5" }),
    );
    await api.getImagePreferences();
    await api.setDefaultImageModel("tokenhub/hy-image-v3.5");
    await api.setDefaultImageModel(null);
    expect(seen.map((s) => [s.method, s.body])).toEqual([
      ["GET", null],
      ["PUT", { defaultImageModel: "tokenhub/hy-image-v3.5" }],
      ["PUT", { defaultImageModel: null }],
    ]);
  });

  test("problem_envelope_surfaces_as_api_error", async () => {
    const { api } = mock(() =>
      json({ error: { code: "conflict", message: "Quote expired.", requestId: "req_1" } }, 409),
    );
    await expect(
      api.createImageGeneration(
        "chat-1",
        { proposalId: "p", quoteId: "q", applyOnSuccess: false },
        "k",
      ),
    ).rejects.toMatchObject({ status: 409 });
  });

  test("terminal_states_are_exactly_the_three_end_states", () => {
    expect(
      ["queued", "running", "succeeded", "failed", "cancelled"].map(isImageJobTerminal),
    ).toEqual([false, false, true, true, true]);
  });

  test("requote_sends_its_key_and_body_to_the_proposal_quotes_route", async () => {
    const quote = {
      quoteId: "q-2",
      maxCredits: 44,
      expiresAt: "2026-12-18T08:40:00.000Z",
      model: "tokenhub/seedream-image-v5.5",
      settings: { size: "2K" },
      prompt: "Blue shapes",
      aspectRatio: "1:1",
    };
    const { api, seen } = mock(() => json(quote));
    const body = { prompt: "Blue shapes", aspectRatio: "1:1", settings: { size: "2K" } };
    expect(await api.requoteImageGeneration("p-1", body, "edit-key-7")).toEqual(quote);
    expect(seen).toEqual([
      {
        url: "https://app.example.test/v1/image-generation-proposals/p-1/quotes",
        method: "POST",
        idempotencyKey: "edit-key-7",
        body,
      },
    ]);
  });

  test("admin_catalog_and_output_url_use_their_routes", async () => {
    const { api, seen } = mock(() => json({ data: [], defaultSettings: {} }));
    await api.listAdminImageModels();
    expect(seen[0]?.url).toBe("https://app.example.test/v1/admin/image-models");
    expect(api.imageGenerationOutputUrl("/v1/image-generations/j-1/output")).toBe(
      "https://app.example.test/v1/image-generations/j-1/output",
    );
  });

  test("stale_quote_reason_reads_only_a_409_with_a_known_reason", async () => {
    const reply = (status: number, reason: string) =>
      mock(() =>
        json(
          { error: { code: "conflict", message: "x", requestId: "r", details: { reason } } },
          status,
        ),
      ).api.createImageGeneration(
        "c",
        { proposalId: "p", quoteId: "q", applyOnSuccess: false },
        "k",
      );
    const reasonOf = (p: Promise<unknown>) => p.then(() => "ok", staleQuoteReason);
    expect(await reasonOf(reply(409, "quote_superseded"))).toBe("quote_superseded");
    expect(await reasonOf(reply(409, "quote_expired"))).toBe("quote_expired");
    expect(await reasonOf(reply(409, "model_unavailable"))).toBeNull();
    expect(await reasonOf(reply(400, "quote_expired"))).toBeNull();
  });

  test("tool_result_frame_carries_a_whole_image_proposal_only", () => {
    const card = {
      proposalId: "p-1",
      quoteId: "q-1",
      quoteExpiresAt: "2026-12-18T08:40:00.000Z",
      prompt: "Blue shapes",
      purpose: "background",
      aspectRatio: "16:9",
      model: "tokenhub/seedream-image-v5.5",
      settings: { size: "2K" },
      maxCredits: 40,
      status: "proposed",
    };
    const frame = (imageProposal: unknown) =>
      decodeChatFrame({
        id: "run:3",
        event: "tool_result",
        data: JSON.stringify({ call_id: "c1", name: "generate_image", ok: true, imageProposal }),
      });
    expect(frame(card)).toMatchObject({ imageProposal: { ...card, placement: null } });
    expect(frame({ ...card, maxCredits: "40" })).not.toHaveProperty("imageProposal");
  });
});
