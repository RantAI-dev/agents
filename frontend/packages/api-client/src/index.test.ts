import { describe, expect, test } from "bun:test";
import { createApiClient } from "./index";

describe("createApiClient (DOM-free)", () => {
  test("injects Authorization Bearer header when token provider returns a token", async () => {
    const seenAuth: Array<string | null> = [];
    const client = createApiClient({
      baseUrl: "https://api.example.test",
      getBearerToken: () => "rsa_test_token_123",
      fetch: async (input) => {
        const req = input instanceof Request ? input : new Request(String(input));
        seenAuth.push(req.headers.get("Authorization"));
        return new Response(
          JSON.stringify({
            status: "ok",
            edition: "onprem",
            version: "0.1.0",
            checkedAt: "2026-11-28T00:00:00.000Z",
            sandbox: { hasKvm: true, hasRunsc: false, selectedDriver: "cube_sandbox_kvm" },
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      },
    });

    const res = await client.GET("/v1/health");
    expect(seenAuth).toEqual(["Bearer rsa_test_token_123"]);
    expect(res.data?.status).toBe("ok");
  });
});
