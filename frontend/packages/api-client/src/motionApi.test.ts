import { describe, expect, test } from "bun:test";
import { ApiRequestError, MotionProofError, createRantaiApi } from "./index";

const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3]);

function proofResponse(
  patch: { version?: string; frame?: string; fingerprint?: string | null; type?: string } = {},
) {
  const headers = new Headers({
    "Content-Type": patch.type ?? "image/png",
    "Cache-Control": "private, max-age=604800",
  });
  if (patch.version !== undefined) headers.set("X-Motion-Version", patch.version);
  else headers.set("X-Motion-Version", "2");
  if (patch.frame !== undefined) headers.set("X-Motion-Frame", patch.frame);
  else headers.set("X-Motion-Frame", "72");
  if (patch.fingerprint !== null) {
    headers.set("X-Motion-Engine-Fingerprint", patch.fingerprint ?? "motion-engine/1");
  }
  return new Response(PNG, { status: 200, headers });
}

function mock(respond: (req: Request) => Response) {
  const seen: { url: string; method: string; accept: string | null; cache: string }[] = [];
  const api = createRantaiApi({
    baseUrl: "https://app.example.test",
    includeCredentials: true,
    fetch: async (input, init) => {
      const req = input instanceof Request ? input : new Request(String(input), init);
      seen.push({
        url: req.url,
        method: req.method,
        accept: req.headers.get("Accept"),
        cache: req.cache,
      });
      return respond(req);
    },
  });
  return { api, seen };
}

describe("motion frame proof client", () => {
  test("confirmed_frame_still_is_private_and_exact", async () => {
    for (const [kind, call, url] of [
      [
        "member",
        (api: ReturnType<typeof createRantaiApi>) => api.motionFrameProof("prism-1", 2, 72),
        "https://app.example.test/v1/prisms/prism-1/versions/2/motion/frames/72",
      ],
      [
        "invite",
        (api: ReturnType<typeof createRantaiApi>) =>
          api.inviteMotionFrameProof("inv_Tok-123", 2, 72),
        "https://app.example.test/s/invite/inv_Tok-123/motion/frames/72",
      ],
    ] as const) {
      const { api, seen } = mock(() => proofResponse());
      const proof = await call(api);
      expect(kind).toBeTruthy();
      expect(proof.version).toBe(2);
      expect(proof.frame).toBe(72);
      expect(proof.engineFingerprint).toBe("motion-engine/1");
      expect([...proof.bytes]).toEqual([...PNG]);
      expect(seen).toHaveLength(1);
      expect(seen[0]).toEqual({
        url,
        method: "GET",
        accept: "image/png",
        cache: "no-store",
      });
    }

    // Wrong or missing private headers never yield a usable proof.
    const badHeaders = [
      { version: "1" },
      { frame: "71" },
      { version: "x" as string },
      { frame: "-1" },
      { fingerprint: null },
      { fingerprint: "not-our-engine" },
      { type: "text/html" },
    ];
    for (const patch of badHeaders) {
      const { api } = mock(() => proofResponse(patch));
      const err = await api.motionFrameProof("prism-1", 2, 72).catch((e: unknown) => e);
      expect(err).toBeInstanceOf(MotionProofError);
    }
    // A negative frame is refused before a request is made.
    const { api: noCall, seen } = mock(() => proofResponse());
    await expect(noCall.motionFrameProof("prism-1", 2, -1)).rejects.toBeInstanceOf(
      MotionProofError,
    );
    expect(seen).toHaveLength(0);

    // Revoked, missing or out-of-range proofs surface as the typed API error (404).
    for (const status of [401, 404]) {
      const { api } = mock(() => new Response(null, { status }));
      const err = await api.motionFrameProof("prism-1", 2, 360).catch((e: unknown) => e);
      expect(err).toBeInstanceOf(ApiRequestError);
      expect((err as ApiRequestError).status).toBe(status);
    }
  });
});
