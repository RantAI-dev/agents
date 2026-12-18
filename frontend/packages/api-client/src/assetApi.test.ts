import { describe, expect, test } from "bun:test";
import { ApiRequestError, assetApprovalOf, createRantaiApi } from "./index";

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

const CHAT = "0193f0a0-0000-7000-8000-0000000000c1";
const PROJECT = "0193f0a0-0000-7000-8000-0000000000d1";
const ASSET = "0193f0a0-0000-7000-8000-0000000000a1";
const PRISM = "0193f0a0-0000-7000-8000-0000000000f1";

const APPROVAL = {
  error: {
    code: "approval_required",
    message: "Confirm the reviewed audience and impact with the returned token.",
    requestId: "req-1",
    details: {
      action: "asset.revoke",
      confirmToken: "v1.1766050000.sig",
      expiresAt: "2026-12-18T08:35:00.000Z",
      expiresInSeconds: 300,
      audience: {
        kind: "asset",
        chatBindings: 1,
        projectBindings: 1,
        projects: [{ kind: "project", projectId: PROJECT, grantCount: 3 }],
      },
      impact: { versionPins: 4, chatBindings: 1, projectBindings: 1, affectedPrisms: 2 },
      affectedArtifacts: {
        count: 2,
        prisms: [
          { prismId: PRISM, title: "Launch deck", versions: [2, 3], latestVersion: 3 },
          { prismId: "bad" },
          { title: "no id" },
        ],
      },
    },
  },
};

describe("asset client", () => {
  test("inventory_lists_send_trimmed_filters_and_cursor", async () => {
    const { api, seen } = mock(() => json({ data: [], nextCursor: null }));
    await api.listChatAssets(CHAT, { q: "  logo ", cursor: "c-2", limit: 24 });
    await api.listProjectAssets(PROJECT, { q: "   ", role: "screenshot" });
    await api.listAssetCatalog();
    expect(seen.map((s) => `${s.method} ${s.url}`)).toEqual([
      `GET https://app.example.test/v1/chats/${CHAT}/assets?q=logo&cursor=c-2&limit=24`,
      `GET https://app.example.test/v1/projects/${PROJECT}/assets?role=screenshot`,
      "GET https://app.example.test/v1/asset-catalog",
    ]);
  });

  test("promotion_sends_token_and_idempotency_key", async () => {
    const { api, seen } = mock(() => json({ id: "new" }, 201));
    await api.promoteAssetToProject(PROJECT, { assetId: ASSET, confirmToken: "t-1" }, "key-1");
    expect(seen).toEqual([
      {
        url: `https://app.example.test/v1/projects/${PROJECT}/assets`,
        method: "POST",
        idempotencyKey: "key-1",
        body: { assetId: ASSET, confirmToken: "t-1" },
      },
    ]);
  });

  test("revoke_and_removal_hit_their_routes", async () => {
    const { api, seen } = mock(() => new Response(null, { status: 204 }));
    await api.revokeAsset(ASSET);
    await api.revokeAsset(ASSET, "t-2");
    await api.removeProjectAsset(PROJECT, ASSET);
    await api.removeProjectAsset(PROJECT, ASSET, "t-3");
    expect(seen.map((s) => [s.method, s.url, s.body])).toEqual([
      ["POST", `https://app.example.test/v1/assets/${ASSET}/revoke`, {}],
      ["POST", `https://app.example.test/v1/assets/${ASSET}/revoke`, { confirmToken: "t-2" }],
      ["DELETE", `https://app.example.test/v1/projects/${PROJECT}/assets/${ASSET}`, {}],
      [
        "DELETE",
        `https://app.example.test/v1/projects/${PROJECT}/assets/${ASSET}`,
        { confirmToken: "t-3" },
      ],
    ]);
  });

  test("version_assets_and_thumbnails_use_absolute_urls", async () => {
    const { api, seen } = mock(() => json({ data: [], nextCursor: null }));
    await api.listPrismVersionAssets(PRISM, 3);
    expect(seen[0]?.url).toBe(`https://app.example.test/v1/prisms/${PRISM}/versions/3/assets`);
    expect(api.assetThumbnailUrl(`/v1/assets/${ASSET}/thumbnail`)).toBe(
      `https://app.example.test/v1/assets/${ASSET}/thumbnail`,
    );
    expect(api.assetThumbnailUrl(ASSET)).toBe(
      `https://app.example.test/v1/assets/${ASSET}/thumbnail`,
    );
  });

  test("approval_required_parses_into_impact_and_token", async () => {
    const { api } = mock(() => json(APPROVAL, 409));
    const err = await api.revokeAsset(ASSET).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiRequestError);
    expect(assetApprovalOf(err)).toEqual({
      action: "asset.revoke",
      confirmToken: "v1.1766050000.sig",
      expiresAt: "2026-12-18T08:35:00.000Z",
      projectGrants: null,
      chatBindings: 1,
      projectBindings: 1,
      versionPins: 4,
      projects: [{ projectId: PROJECT, grantCount: 3 }],
      artifactCount: 2,
      artifacts: [
        { prismId: PRISM, title: "Launch deck", versions: [2, 3], latestVersion: 3 },
        { prismId: "bad", title: "", versions: [], latestVersion: 0 },
      ],
    });
  });

  test("promotion_approval_reads_the_destination_project", async () => {
    const { api } = mock(() =>
      json(
        {
          error: {
            code: "approval_required",
            message: "m",
            requestId: "r",
            details: {
              action: "asset.promote",
              confirmToken: "t",
              expiresAt: "2026-12-18T08:35:00.000Z",
              audience: { kind: "project", projectId: PROJECT, grantCount: 5 },
              impact: { projectGrants: 5 },
              affectedArtifacts: { count: 0, prisms: [] },
            },
          },
        },
        409,
      ),
    );
    const err = await api
      .promoteAssetToProject(PROJECT, { assetId: ASSET }, "k")
      .catch((e: unknown) => e);
    const approval = assetApprovalOf(err);
    expect(approval?.projectGrants).toBe(5);
    expect(approval?.projects).toEqual([{ projectId: PROJECT, grantCount: 5 }]);
  });

  test("other_conflicts_are_not_approvals", async () => {
    const { api } = mock(() =>
      json({ error: { code: "conflict", message: "Still processing.", requestId: "r" } }, 409),
    );
    const err = await api
      .promoteAssetToProject(PROJECT, { assetId: ASSET }, "k")
      .catch((e: unknown) => e);
    expect(assetApprovalOf(err)).toBeNull();
    expect(assetApprovalOf(new Error("x"))).toBeNull();
  });
});
