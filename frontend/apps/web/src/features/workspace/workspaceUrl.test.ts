import { describe, expect, test } from "bun:test";
import { pathForChat, pathForProject, pathForView, routeTargetFromPath } from "./workspaceUrl";

describe("workspace URL routing", () => {
  test("maps every workspace destination to a real path and back", () => {
    const views = ["chat", "search", "projects", "agents", "prisms", "tools", "knowledge"] as const;
    for (const view of views) {
      const path = pathForView(view);
      expect(routeTargetFromPath(path)).toEqual({ view, chatId: null, projectId: null });
    }
  });

  test("parses chat and project deep links and trailing slashes", () => {
    const id = "0193b5c2-0000-7000-8000-0000000000d1";
    expect(pathForChat(id)).toBe(`/chat/${id}`);
    expect(routeTargetFromPath(`/chat/${id}`)).toEqual({
      view: "chat",
      chatId: id,
      projectId: null,
    });
    expect(pathForProject(id)).toBe(`/projects/${id}`);
    expect(routeTargetFromPath(`/projects/${id}`)).toEqual({
      view: "projects",
      chatId: null,
      projectId: id,
    });
    expect(routeTargetFromPath("/agents/")).toEqual({
      view: "agents",
      chatId: null,
      projectId: null,
    });
    expect(routeTargetFromPath("/tools/servers")).toEqual({
      view: "tools",
      chatId: null,
      projectId: null,
    });
    expect(routeTargetFromPath("/unknown")).toEqual({
      view: "chat",
      chatId: null,
      projectId: null,
    });
  });
});
