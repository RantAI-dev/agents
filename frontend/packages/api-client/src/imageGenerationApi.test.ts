import { describe, expect, test } from "bun:test";
import { createRantaiApi, imageModelPath, isImageJobTerminal } from "./index";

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
        fallbackOrder: null,
        perJobCreditCap: null,
        monthlyCreditCap: null,
        defaultSettings: {},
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
});
