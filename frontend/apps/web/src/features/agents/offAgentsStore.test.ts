import { describe, expect, test } from "bun:test";
import type { ChatSessionDto } from "@rantai/api-client";
import { turnTarget } from "../workspace/turnTarget";
import { savedChatMode } from "../workspace/useAgentModel";
import { OffAgentsStore } from "./offAgentsStore";

const DESK = "a-desk";
const settle = () => new Promise((done) => setTimeout(done, 0));

/** A server that answers each write only when told to, in whatever order the test picks. */
function server(initial: string[] = []) {
  const held = new Set(initial);
  const waiting: { off: boolean; finish: (ok: boolean, applied?: boolean) => void }[] = [];
  const write = (off: boolean) => (id: string) =>
    new Promise<void>((resolve, reject) => {
      waiting.push({
        off,
        finish: (ok, applied = ok) => {
          if (applied) {
            if (off) held.add(id);
            else held.delete(id);
          }
          if (ok) resolve();
          else reject(new Error("lost"));
        },
      });
    });
  const api = {
    listOffAgents: async () => ({ agentIds: [...held] }),
    turnAgentOff: write(true),
    turnAgentOn: write(false),
  };
  return { api, held, waiting };
}

async function loaded(initial: string[] = []) {
  const s = server(initial);
  const store = new OffAgentsStore(s.api);
  await store.load();
  return { ...s, store };
}

const shownOff = (store: OffAgentsStore) => store.get().ids?.has(DESK);

describe("the off-agents store", () => {
  test("off and straight back on ends the same on screen and on the server", async () => {
    const { store, held, waiting } = await loaded();
    store.set(DESK, true);
    store.set(DESK, false);
    expect(shownOff(store)).toBe(false);
    expect(waiting).toHaveLength(1);
    waiting[0]?.finish(true);
    await settle();
    expect(waiting.map((w) => w.off)).toEqual([true, false]);
    waiting[1]?.finish(true);
    await settle();
    expect([shownOff(store), held.has(DESK)]).toEqual([false, false]);
  });

  test("a refused change goes back to what the server holds, however often it was toggled", async () => {
    const { store, waiting } = await loaded();
    store.set(DESK, true);
    store.set(DESK, false);
    store.set(DESK, true);
    expect(waiting).toHaveLength(1);
    waiting[0]?.finish(false);
    await settle();
    expect(shownOff(store)).toBe(false);
    expect(store.get().failedId).toBe(DESK);
    store.set(DESK, true);
    expect(store.get().failedId).toBeNull();
    waiting[1]?.finish(true);
    await settle();
    expect(shownOff(store)).toBe(true);
  });

  test("a change that was saved but whose reply got lost is not reported as failed", async () => {
    const { store, waiting } = await loaded();
    store.set(DESK, true);
    waiting[0]?.finish(false, true);
    await settle();
    expect(shownOff(store)).toBe(true);
    expect(store.get().failedId).toBeNull();
  });

  test("a list read before a change does not undo it, and a later one is shown", async () => {
    const { store, held, waiting } = await loaded();
    const early = store.load();
    store.set(DESK, true);
    await early;
    expect(shownOff(store)).toBe(true);
    waiting[0]?.finish(true);
    await settle();
    held.delete(DESK);
    await store.load();
    expect(shownOff(store)).toBe(false);
  });

  test("a list that cannot be read says so, and stays unknown", async () => {
    const { api } = server();
    const store = new OffAgentsStore({
      ...api,
      listOffAgents: () => Promise.reject(new Error("down")),
    });
    expect(await store.load()).toBe(false);
    expect(store.get().ids).toBeNull();
  });
});

describe("the agent a saved chat goes on with", () => {
  const next = (session: Pick<ChatSessionDto, "agentId" | "routingMode">) =>
    turnTarget({
      selectedAgentId: session.agentId ?? null,
      chatMode: savedChatMode(session),
      defaultJustChatId: "a-just",
      defaultKnowledgeId: "a-know",
      model: "nano",
      modelChosen: false,
    });

  test("an Auto chat asks Auto, whatever the chat before it was on", () => {
    const target = next({ agentId: null, routingMode: "auto" });
    expect([target.agentId, target.routing]).toEqual([null, "auto"]);
  });

  test("a chat on one agent keeps it", () => {
    expect(next({ agentId: DESK, routingMode: "fixed" }).agentId).toBe(DESK);
    expect(next({ agentId: null, routingMode: "fixed" }).agentId).toBe("a-just");
  });
});
