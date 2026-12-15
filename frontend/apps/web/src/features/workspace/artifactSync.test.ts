import { describe, expect, test } from "bun:test";
import { errorEnvelope, json, mockApi } from "../../lib/testing";
import { PrismConflictError, saveVersion } from "../prisms/prismModel";
import {
  EMPTY_REGISTRY,
  NewerVersionError,
  type NotSavedError,
  changedChecks,
  loadRegistry,
  saveArtifact,
} from "./artifactSync";
import type { ParsedArtifact } from "./artifacts";
import { PROSE_BLOCK_ORDINAL, openBlock } from "./openInPrism";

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

const CHAT = "chat-1";
const ANSWER = "0193b5c2-0000-7000-8000-0000000000c1";
const SAVE = `/v1/chats/${CHAT}/prisms/save`;

function savedAs(version: number, bindingKey = "counter") {
  return json({
    prismId: PRISM,
    kind: "react",
    latestVersion: version,
    bindingKey,
    occurrence: {
      messageId: ANSWER,
      ordinal: 0,
      slug: bindingKey,
      bindingKey,
      prismId: PRISM,
      version,
      contentSha256: "",
      status: "saved",
    },
  });
}

describe("the server's saved artifacts", () => {
  test("a tag card names the stored answer and never sends its text", async () => {
    const { api, seen } = mockApi(() => savedAs(2));
    const r = await saveArtifact(api, EMPTY_REGISTRY, CHAT, ANSWER, 0, artifact("v2 body"));
    expect(seen).toHaveLength(1);
    expect(seen[0]).toMatchObject({ method: "POST", path: SAVE });
    expect(seen[0]?.body).toEqual({ messageId: ANSWER, ordinal: 0 });
    expect(r.occurrence).toEqual({ prismId: PRISM, version: 2 });
    expect(r.registry.seen[`${ANSWER}#0`]).toEqual(r.occurrence);
  });

  test("a code block goes out with its source", async () => {
    const { api, seen } = mockApi(() => savedAs(1, `${ANSWER}:0:fence-code-1`));
    const script = artifact("console.log(1)", {
      kind: "code",
      title: "Script",
      origin: "fence",
      language: "javascript",
    });
    await saveArtifact(api, EMPTY_REGISTRY, CHAT, ANSWER, 0, script);
    expect(seen[0]?.body).toMatchObject({
      fence: { kind: "code", language: "javascript", title: "Script", body: "console.log(1)" },
    });
  });

  test("newer versions are replaced only when the person names the head they saw", async () => {
    const { api, seen } = mockApi((req) => {
      const body = req.body as { replaceNewer?: boolean; expectedVersion?: number };
      return body.replaceNewer && body.expectedVersion === 3
        ? savedAs(4)
        : errorEnvelope(409, "prism_conflict", "newer", { prismId: PRISM, latestVersion: 3 });
    });
    const card = [EMPTY_REGISTRY, CHAT, ANSWER, 0, artifact("x")] as const;
    const refused = await saveArtifact(api, ...card).catch((e: unknown) => e);
    expect(refused).toBeInstanceOf(NewerVersionError);
    expect((refused as NewerVersionError).latestVersion).toBe(3);
    const saved = await saveArtifact(api, ...card, { replace: 3 });
    expect(saved.occurrence.version).toBe(4);
    expect(seen[1]?.body).toMatchObject({ replaceNewer: true, expectedVersion: 3 });
  });

  test("a recorded conflict clears once the replace saves", async () => {
    const { api } = mockApi(() => savedAs(4));
    const registry = { seen: {}, conflicts: { [`${ANSWER}#0`]: 3 } };
    const r = await saveArtifact(api, registry, CHAT, ANSWER, 0, artifact("x"), { replace: 3 });
    expect(r.registry.conflicts).toEqual({});
  });

  test("a draft is refused and a cut-off answer saves only when kept", async () => {
    const { api, seen } = mockApi((req) => {
      const body = req.body as { ordinal: number; keepIncomplete?: boolean };
      if (body.ordinal === 0) return errorEnvelope(409, "prism_draft_not_saved", "draft");
      if (body.ordinal === 2) return errorEnvelope(400, "prism_placeholder_unrestored", "p");
      return body.keepIncomplete ? savedAs(1) : errorEnvelope(409, "prism_answer_truncated", "cut");
    });
    const reason = (ordinal: number) =>
      saveArtifact(api, EMPTY_REGISTRY, CHAT, ANSWER, ordinal, artifact("x")).catch(
        (e: unknown) => (e as NotSavedError).reason,
      );
    expect(await reason(0)).toBe("draft");
    expect(await reason(2)).toBe("placeholder");
    expect(await reason(1)).toBe("cut-off");
    const kept = await saveArtifact(api, EMPTY_REGISTRY, CHAT, ANSWER, 1, artifact("x"), {
      keepIncomplete: true,
    });
    expect(kept.occurrence.version).toBe(1);
    expect(seen.at(-1)?.body).toMatchObject({ keepIncomplete: true });
  });

  test("a chat's list leaves out deleted Prisms, so their cards save anew", async () => {
    const entry = (bindingKey: string, status: string) => ({
      slug: bindingKey,
      bindingKey,
      prismId: PRISM,
      kind: "react",
      latestVersion: 3,
      latestSha256: "",
      status,
    });
    const card = (messageId: string, status: string) => ({
      messageId,
      ordinal: 0,
      slug: "kpi",
      bindingKey: "kpi",
      prismId: PRISM,
      version: 3,
      contentSha256: "",
      status,
    });
    const { api } = mockApi(() =>
      json({
        bindings: [entry("kpi", "conflict"), entry("gone", "failed")],
        occurrences: [card("m1", "saved"), card("m2", "failed")],
      }),
    );
    expect(await loadRegistry(api, CHAT)).toEqual({
      seen: { "m1#0": { prismId: PRISM, version: 3 } },
      conflicts: {},
    });
  });

  test("a queued check keeps the card asking; a checker that could not run is said", async () => {
    const occ = (messageId: string, validationStatus: string) => ({
      messageId,
      ordinal: 0,
      prismId: PRISM,
      version: 2,
      status: "saved",
      validationStatus,
    });
    const { api } = mockApi(() =>
      json({ bindings: [], occurrences: [occ("m1", "pending"), occ("m2", "unavailable")] }),
    );
    expect((await loadRegistry(api, CHAT)).seen).toEqual({
      "m1#0": { prismId: PRISM, version: 2, check: "checking" },
      "m2#0": { prismId: PRISM, version: 2, check: "unchecked" },
    });
  });

  test("a conflict row names the head it lost to and is not a saved version", async () => {
    const { api } = mockApi(() =>
      json({
        bindings: [],
        occurrences: [
          { messageId: "m1", ordinal: 0, prismId: PRISM, version: 5, status: "saved" },
          {
            messageId: "m2",
            ordinal: 0,
            prismId: PRISM,
            version: 5,
            status: "saved",
            outcome: "conflict",
            baseVersion: 4,
          },
        ],
      }),
    );
    expect(await loadRegistry(api, CHAT)).toEqual({
      seen: { "m1#0": { prismId: PRISM, version: 5 } },
      conflicts: { "m2#0": 5 },
    });
  });
});

describe("the server's check of a saved version", () => {
  const seenAs = async (over: object) => {
    const { api } = mockApi(() =>
      json({
        bindings: [],
        occurrences: [
          { messageId: "m1", ordinal: 0, prismId: PRISM, version: 1, status: "saved", ...over },
        ],
      }),
    );
    return loadRegistry(api, CHAT);
  };
  const card = (r: Awaited<ReturnType<typeof seenAs>>) => r.seen["m1#0"];

  test("says what is still going on and what stayed broken", async () => {
    expect(card(await seenAs({ validationStatus: "ok", repairStatus: "repaired" }))).toEqual({
      prismId: PRISM,
      version: 1,
    });
    expect(card(await seenAs({ validationStatus: "checking" }))?.check).toBe("checking");
    const fixing = await seenAs({ validationStatus: "invalid", repairStatus: "repairing" });
    expect(card(fixing)?.check).toBe("fixing");
    expect(card(await seenAs({ validationStatus: "invalid" }))).toMatchObject({
      check: "broken",
      unrepaired: true,
    });
    const gaveUp = card(await seenAs({ validationStatus: "invalid", repairStatus: "failed" }));
    expect(gaveUp).toEqual({ prismId: PRISM, version: 1, check: "broken" });
  });

  test("a repaired card moves to the new version; an unchanged one is left alone", async () => {
    const before = await seenAs({ validationStatus: "invalid", repairStatus: "repairing" });
    const after = await seenAs({ version: 2, validationStatus: "ok", repairStatus: "repaired" });
    expect(changedChecks(before, after)).toEqual([
      { from: { prismId: PRISM, version: 1, check: "fixing" }, to: { prismId: PRISM, version: 2 } },
    ]);
    expect(changedChecks(after, after)).toEqual([]);
  });
});

describe("optimistic lock on saveVersion", () => {
  test("sends expectedBaseVersion and turns a 409 into PrismConflictError", async () => {
    const { api, seen } = mockApi(() => errorEnvelope(409, "conflict", "Version conflict"));
    const err = await saveVersion(api, PRISM, "<p>x</p>", {
      expectedBaseVersion: 4,
    }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(PrismConflictError);
    expect((err as PrismConflictError).expectedBaseVersion).toBe(4);
    // No entry file: naming one here once turned every edited script into TypeScript.
    expect(seen[0]?.body).toEqual({ bodyContent: "<p>x</p>", expectedBaseVersion: 4 });
  });

  test("without a lock the field is omitted, as before", async () => {
    const { api, seen } = mockApi(() =>
      json({ id: "v", version: 2, bodyContent: "", contentSha256: "", createdAt: "" }, 201),
    );
    await saveVersion(api, PRISM, "<p>x</p>");
    expect(seen[0]?.body).not.toHaveProperty("expectedBaseVersion");
  });
});

describe("Open in Prism", () => {
  const block = { kind: "svg" as const, body: "<svg/>\n" };

  test("saves the block as the answer's occurrence, so a reload finds the same Prism", async () => {
    const { api, seen } = mockApi(() => savedAs(1, "fence-svg-1001"));
    const made = await openBlock(api, CHAT, ANSWER, block, "Logo");
    expect(made).toEqual({ prismId: PRISM, version: 1 });
    expect(seen[0]).toMatchObject({ method: "POST", path: SAVE });
    expect(seen[0]?.body).toEqual({
      messageId: ANSWER,
      ordinal: PROSE_BLOCK_ORDINAL,
      fence: { kind: "svg", language: null, title: "Logo", body: "<svg/>\n" },
    });
  });

  test("a second press opens the same Prism; a failed one can be tried again", async () => {
    let down = true;
    const { api, seen } = mockApi(() =>
      down ? errorEnvelope(503, "unavailable", "down") : savedAs(1, "fence-svg-1001"),
    );
    const open = () => openBlock(api, "c1", ANSWER, block);
    await expect(open()).rejects.toThrow();
    down = false;
    expect(await Promise.all([open(), open()])).toHaveLength(2);
    expect(seen).toHaveLength(2);
  });

  test("a Prism edited since it was saved opens at its latest version", async () => {
    const { api } = mockApi(() =>
      errorEnvelope(409, "prism_conflict", "moved", { prismId: PRISM, latestVersion: 4 }),
    );
    expect(await openBlock(api, "c2", ANSWER, block)).toEqual({ prismId: PRISM, version: 4 });
  });
});
