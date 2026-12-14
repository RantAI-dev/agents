import { describe, expect, test } from "bun:test";
import { errorEnvelope, json, mockApi } from "../../lib/testing";
import { PrismConflictError, saveVersion } from "../prisms/prismModel";
import {
  EMPTY_REGISTRY,
  hydrateRegistryFromServer,
  persistArtifact,
  slugForPrism,
} from "./artifactSync";
import type { ParsedArtifact } from "./artifacts";
import { openBlock } from "./openInPrism";

const PRISM = "0193b5c2-0000-7000-8000-0000000000b1";

function artifact(body: string, over: Partial<ParsedArtifact> = {}): ParsedArtifact {
  return {
    slug: "counter",
    kind: "react",
    title: "Counter",
    body,
    streaming: false,
    origin: "tag",
    language: null,
    ...over,
  };
}

function prismServer(opts: { conflictOnce?: boolean } = {}) {
  let latest = 0;
  let conflicted = false;
  return mockApi((req) => {
    if (req.method === "POST" && req.path === "/v1/prisms") {
      latest = 1;
      return json(
        { id: PRISM, title: "Counter", kind: "react", latestVersion: 1, createdAt: "" },
        201,
      );
    }
    if (req.method === "POST" && req.path.endsWith("/versions")) {
      const expected = (req.body as { expectedBaseVersion?: number }).expectedBaseVersion;
      if (opts.conflictOnce && !conflicted) {
        conflicted = true;
        latest += 1; // someone saved in the studio meanwhile
        return errorEnvelope(409, "conflict", "Version conflict");
      }
      if (expected !== undefined && expected !== latest) {
        return errorEnvelope(409, "conflict", "Version conflict");
      }
      latest += 1;
      return json(
        {
          id: `v${latest}`,
          version: latest,
          bodyContent: "",
          contentSha256: "",
          createdAt: "",
          manifestObjectKey: "",
        },
        201,
      );
    }
    if (req.method === "GET") {
      return json({
        prism: { id: PRISM, title: "Counter", kind: "react", latestVersion: latest, createdAt: "" },
        versions: [],
      });
    }
    return errorEnvelope(404, "not_found", "x");
  });
}

describe("artifact → Prism persistence", () => {
  test("first slug creates the Prism, a repeat versions it v1 → v2 → v3 with a lock", async () => {
    const { api, seen } = prismServer();
    let reg = EMPTY_REGISTRY;
    const r1 = await persistArtifact(api, reg, "a1", 0, artifact("v1 body"));
    reg = r1.registry;
    expect(r1.occurrence).toEqual({ prismId: PRISM, version: 1 });
    expect(seen[0]).toMatchObject({ method: "POST", path: "/v1/prisms" });
    expect(seen[0]?.body).toMatchObject({ kind: "react", title: "Counter", entryFile: "App.tsx" });

    const r2 = await persistArtifact(api, reg, "a2", 0, artifact("v2 body"));
    reg = r2.registry;
    expect(r2.occurrence).toEqual({ prismId: PRISM, version: 2 });
    const r3 = await persistArtifact(api, reg, "a3", 0, artifact("v3 body"));
    expect(r3.occurrence.version).toBe(3);

    const versionPosts = seen.filter((r) => r.path.endsWith("/versions"));
    expect(
      versionPosts.map((r) => (r.body as { expectedBaseVersion: number }).expectedBaseVersion),
    ).toEqual([1, 2]);
    expect(versionPosts[0]?.body).toMatchObject({ bodyContent: "v2 body", entryFile: "App.tsx" });
    expect(slugForPrism(r3.registry, PRISM)).toBe("counter");
  });

  test("the same card is saved once, and an unchanged repeat mints no version", async () => {
    const { api, seen } = prismServer();
    const r1 = await persistArtifact(api, EMPTY_REGISTRY, "a1", 0, artifact("same"));
    const again = await persistArtifact(api, r1.registry, "a1", 0, artifact("same"));
    expect(again.occurrence).toEqual(r1.occurrence);
    const repeat = await persistArtifact(api, r1.registry, "a2", 0, artifact("same"));
    expect(repeat.occurrence).toEqual({ prismId: PRISM, version: 1 });
    expect(seen).toHaveLength(1);
  });

  test("an older body re-links to the exact version that holds it", async () => {
    const { api, seen } = prismServer();
    const r1 = await persistArtifact(api, EMPTY_REGISTRY, "a1", 0, artifact("one"));
    const r2 = await persistArtifact(api, r1.registry, "a2", 0, artifact("two"));
    const reopened = await persistArtifact(api, r2.registry, "server-a1", 0, artifact("one"));
    expect(reopened.occurrence.version).toBe(1);
    expect(seen).toHaveLength(2);
  });

  test("a version saved elsewhere meanwhile is never replaced unasked", async () => {
    const { api, seen } = prismServer({ conflictOnce: true });
    const r1 = await persistArtifact(api, EMPTY_REGISTRY, "a1", 0, artifact("one"));
    const second = [r1.registry, "a2", 0, artifact("two"), null] as const;
    await expect(persistArtifact(api, ...second)).rejects.toBeInstanceOf(PrismConflictError);
    expect(seen).toHaveLength(2);

    const chosen = await persistArtifact(api, ...second, true);
    expect((seen[3]?.body as { expectedBaseVersion: number }).expectedBaseVersion).toBe(2);
    expect(chosen.occurrence.version).toBe(3);
  });

  test("a tag without an id never versions another answer's Prism", async () => {
    const { api, seen } = prismServer();
    const r1 = await persistArtifact(
      api,
      EMPTY_REGISTRY,
      "a1",
      0,
      artifact("x", { unnamed: true }),
    );
    await persistArtifact(api, r1.registry, "a2", 0, artifact("y", { unnamed: true }));
    expect(seen.map((r) => r.path)).toEqual(["/v1/prisms", "/v1/prisms"]);
  });

  test("a changed kind or a raw fence never versions another Prism", async () => {
    const { api, seen } = prismServer();
    const r1 = await persistArtifact(api, EMPTY_REGISTRY, "a1", 0, artifact("x"));
    await persistArtifact(api, r1.registry, "a2", 0, artifact("<svg/>", { kind: "svg" }));
    await persistArtifact(
      api,
      r1.registry,
      "a3",
      0,
      artifact("flowchart LR", { kind: "react", origin: "fence", slug: "counter" }),
    );
    expect(seen.filter((r) => r.path === "/v1/prisms")).toHaveLength(3);
    expect(seen.some((r) => r.path.endsWith("/versions"))).toBe(false);
  });

  test("python code artifacts are saved as main.py so the sandbox runs Python", async () => {
    const { api, seen } = prismServer();
    await persistArtifact(
      api,
      EMPTY_REGISTRY,
      "a1",
      0,
      artifact("print(1)", { kind: "code", language: "python", slug: "plot" }),
    );
    expect(seen[0]?.body).toMatchObject({
      kind: "code",
      entryFile: "main.py",
      files: [{ path: "main.py", contentType: "text/x-python" }],
    });
  });
});

describe("optimistic lock on saveVersion", () => {
  test("sends expectedBaseVersion and turns a 409 into PrismConflictError", async () => {
    const { api, seen } = mockApi(() => errorEnvelope(409, "conflict", "Version conflict"));
    const err = await saveVersion(api, PRISM, "html", "<p>x</p>", {
      expectedBaseVersion: 4,
    }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(PrismConflictError);
    expect((err as PrismConflictError).expectedBaseVersion).toBe(4);
    expect(seen[0]?.body).toMatchObject({ bodyContent: "<p>x</p>", expectedBaseVersion: 4 });
  });

  test("without a lock the field is omitted, as before", async () => {
    const { api, seen } = mockApi(() =>
      json({ id: "v", version: 2, bodyContent: "", contentSha256: "", createdAt: "" }, 201),
    );
    await saveVersion(api, PRISM, "html", "<p>x</p>");
    expect(seen[0]?.body).not.toHaveProperty("expectedBaseVersion");
  });

  test("hydrateRegistryFromServer merges server bindings and occurrences across devices", async () => {
    const { api } = mockApi((req) => {
      if (req.method === "GET" && req.path === "/v1/chats/chat-1/prisms") {
        return json({
          bindings: [
            {
              slug: "kpi-board",
              prismId: PRISM,
              kind: "react",
              latestVersion: 3,
              latestSha256: "sha-v3",
            },
          ],
          occurrences: [
            {
              messageId: "msg-9",
              ordinal: 0,
              slug: "kpi-board",
              prismId: PRISM,
              version: 3,
              contentSha256: "sha-v3",
            },
          ],
        });
      }
      return errorEnvelope(404, "not_found", "x");
    });
    const hydrated = await hydrateRegistryFromServer(api, "chat-1", EMPTY_REGISTRY);
    expect(hydrated.slugs["kpi-board"]).toMatchObject({
      prismId: PRISM,
      latestVersion: 3,
      sha: "sha-v3",
    });
    expect(hydrated.seen["msg-9#0"]).toEqual({
      prismId: PRISM,
      version: 3,
      slug: "kpi-board",
    });
  });

  test("stale legacy a-2 occurrence for another slug never hijacks a new edit of an existing Prism", async () => {
    const LANDING = "0193b5c2-0000-7000-8000-0000000000a1";
    const SATE = PRISM;
    const { api } = mockApi((req) => {
      if (req.method === "GET" && req.path === "/v1/chats/chat-taichan/prisms") {
        return json({
          bindings: [
            {
              slug: "taichan-solo-landing",
              prismId: LANDING,
              kind: "react",
              latestVersion: 1,
              latestSha256: "sha-landing",
            },
            {
              slug: "taichan-sate-3d",
              prismId: SATE,
              kind: "react",
              latestVersion: 1,
              latestSha256: "sha-sate-v1",
            },
          ],
          occurrences: [
            {
              messageId: "a-2",
              ordinal: 0,
              slug: "taichan-solo-landing",
              prismId: LANDING,
              version: 1,
              contentSha256: "sha-landing",
            },
          ],
        });
      }
      if (req.method === "POST" && req.path === `/v1/prisms/${SATE}/versions`) {
        return json(
          {
            id: "v2",
            version: 2,
            bodyContent: "",
            contentSha256: "",
            createdAt: "",
            manifestObjectKey: "",
          },
          201,
        );
      }
      if (req.method === "PUT" && req.path === "/v1/chats/chat-taichan/prisms/occurrences") {
        return new Response(null, { status: 204 });
      }
      return errorEnvelope(404, "not_found", "x");
    });

    const hydrated = await hydrateRegistryFromServer(api, "chat-taichan", {
      slugs: {},
      seen: { "a-2#0": { prismId: LANDING, version: 1 } },
    });
    expect(hydrated.seen["a-2#0"]).toBeUndefined();

    // Even if a colliding message id were passed, slug/binding validation still versions SATE to v2.
    const saved = await persistArtifact(
      api,
      hydrated,
      "a-2",
      0,
      artifact("sate 10 tusuk", {
        slug: "taichan-sate-3d",
        title: "Sate Taichan 3D Interaktif — 10 Tusuk",
      }),
      "chat-taichan",
    );
    expect(saved.occurrence).toEqual({ prismId: SATE, version: 2 });
  });
});

describe("Open in Prism", () => {
  test("a second press opens the same Prism; a failed one can be tried again", async () => {
    let down = true;
    const { api, seen } = mockApi(() =>
      down
        ? errorEnvelope(503, "unavailable", "down")
        : json({ id: PRISM, title: "T", kind: "svg", latestVersion: 1, createdAt: "" }, 201),
    );
    const open = () => openBlock(api, "c1", { kind: "svg", body: "<svg/>" });
    await expect(open()).rejects.toThrow();
    down = false;
    expect(await Promise.all([open(), open()])).toHaveLength(2);
    expect(seen).toHaveLength(2);
  });
});
