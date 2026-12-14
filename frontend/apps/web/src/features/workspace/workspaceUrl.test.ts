import { describe, expect, test } from "bun:test";
import {
  pathForChat,
  pathForKnowledge,
  pathForPrism,
  pathForProject,
  pathForView,
  routeTargetFromPath,
} from "./workspaceUrl";

const CLOSED = { chatId: null, projectId: null, kbId: null, docId: null, prismId: null };

describe("workspace URL routing", () => {
  test("maps every workspace destination to a real path and back", () => {
    const views = ["chat", "search", "projects", "agents", "prisms", "tools", "knowledge"] as const;
    for (const view of views) {
      const path = pathForView(view);
      expect(routeTargetFromPath(path)).toEqual({ ...CLOSED, view });
    }
  });

  test("parses chat and project deep links and trailing slashes", () => {
    const id = "0193b5c2-0000-7000-8000-0000000000d1";
    expect(pathForChat(id)).toBe(`/chat/${id}`);
    expect(routeTargetFromPath(`/chat/${id}`)).toEqual({ ...CLOSED, view: "chat", chatId: id });
    expect(pathForProject(id)).toBe(`/projects/${id}`);
    expect(routeTargetFromPath(`/projects/${id}`)).toEqual({
      ...CLOSED,
      view: "projects",
      projectId: id,
    });
    expect(pathForPrism(null)).toBe("/prisms");
    expect(routeTargetFromPath(pathForPrism(id))).toEqual({
      ...CLOSED,
      view: "prisms",
      prismId: id,
    });
    expect(routeTargetFromPath("/agents/")).toEqual({ ...CLOSED, view: "agents" });
    expect(routeTargetFromPath("/tools/servers")).toEqual({ ...CLOSED, view: "tools" });
    expect(routeTargetFromPath("/unknown")).toEqual({ ...CLOSED, view: "chat" });
  });

  test("an open knowledge base and document round-trip through the address", () => {
    expect(pathForKnowledge(null)).toBe("/knowledge");
    expect(routeTargetFromPath(pathForKnowledge("kb 1"))).toEqual({
      ...CLOSED,
      view: "knowledge",
      kbId: "kb 1",
    });
    expect(routeTargetFromPath(`${pathForKnowledge("kb1", "doc1")}/`)).toEqual({
      ...CLOSED,
      view: "knowledge",
      kbId: "kb1",
      docId: "doc1",
    });
    expect(routeTargetFromPath("/knowledge/a/b/c")).toEqual({ ...CLOSED, view: "knowledge" });
    // A broken escape opens the start page instead of throwing in the router.
    expect(routeTargetFromPath("/knowledge/%E0%A4%A")).toEqual({ ...CLOSED, view: "knowledge" });
  });
});
