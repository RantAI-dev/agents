import { describe, expect, test } from "bun:test";
import type { ProjectDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { json, mockApi } from "../../lib/testing";
import {
  ProjectsView,
  createProjectFrom,
  formFromProject,
  removeProject,
  saveProject,
  upsertProject,
} from "./ProjectsView";

const noop = () => undefined;

function project(over: Partial<ProjectDto> = {}): ProjectDto {
  return {
    id: "0193b5c2-0000-7000-8000-0000000000c1",
    name: "Q3 launch",
    description: "Pricing and launch work",
    instructions: "Write in plain English.",
    createdAt: "2026-11-28T08:00:00.000Z",
    updatedAt: "2026-11-28T08:00:00.000Z",
    ...over,
  };
}

const OTHER = project({ id: "0193b5c2-0000-7000-8000-0000000000c2", name: "Board review" });

describe("projects", () => {
  test("read-only without an API, as existing callers use it", () => {
    const html = renderToStaticMarkup(<ProjectsView projects={[project()]} />);
    expect(html).toContain("Q3 launch");
    expect(html).not.toContain("New project");
    expect(html).not.toContain("New chat in project");
    expect(renderToStaticMarkup(<ProjectsView projects={[]} />)).toContain("No projects yet");
  });

  test("with an API, offers create, edit and New chat in project", () => {
    const { api } = mockApi(() => json({}));
    const html = renderToStaticMarkup(
      <ProjectsView
        projects={[project(), OTHER]}
        api={api}
        onProjectsChange={noop}
        onStartChatInProject={noop}
      />,
    );
    expect(html).toContain(">New project<");
    expect(html).toContain('aria-label="Edit Q3 launch"');
    expect(html.match(/>New chat in project</g)).toHaveLength(2);
  });

  test("create posts name, description and instructions", async () => {
    const { api, seen } = mockApi((req) => json({ ...project(), ...(req.body as object) }, 201));
    const created = await createProjectFrom(api, {
      name: "  Vendor ops ",
      description: " Contracts ",
      instructions: "Cite the clause.",
    });
    expect(seen[0]?.method).toBe("POST");
    expect(seen[0]?.path).toBe("/v1/projects");
    expect(seen[0]?.body).toEqual({
      name: "Vendor ops",
      description: "Contracts",
      instructions: "Cite the clause.",
    });
    const list = upsertProject([project()], { ...created, id: "new" });
    expect(list.map((p) => p.id)).toEqual(["new", project().id]);
  });

  test("editing instructions PATCHes the project and keeps its place", async () => {
    const { api, seen } = mockApi((req) => json({ ...project(), ...(req.body as object) }));
    const form = { ...formFromProject(project()), instructions: "Answer in Bahasa Indonesia." };
    const saved = await saveProject(api, project().id, form);
    expect(seen[0]?.method).toBe("PATCH");
    expect(seen[0]?.path).toBe(`/v1/projects/${project().id}`);
    expect(seen[0]?.body).toMatchObject({ instructions: "Answer in Bahasa Indonesia." });
    const list = upsertProject([OTHER, project()], saved);
    expect(list.map((p) => p.instructions)).toEqual([
      OTHER.instructions,
      "Answer in Bahasa Indonesia.",
    ]);
  });

  test("the edit dialog is prefilled and offers delete and New chat in project", () => {
    const { api } = mockApi(() => json({}));
    const html = renderToStaticMarkup(
      <ProjectsView
        projects={[project()]}
        api={api}
        onStartChatInProject={noop}
        initialEditing={{ kind: "edit", project: project() }}
      />,
    );
    expect(html).toContain("Edit project");
    expect(html).toContain("Write in plain English.</textarea>");
    expect(html).toContain(">Delete<");
    expect(html).toContain(">Save<");
  });

  test("delete calls DELETE /v1/projects/{id} and drops it from the list", async () => {
    const { api, seen } = mockApi(() => new Response(null, { status: 204 }));
    await api.deleteProject(project().id);
    expect(seen[0]?.method).toBe("DELETE");
    expect(seen[0]?.path).toBe(`/v1/projects/${project().id}`);
    expect(removeProject([project(), OTHER], project().id)).toEqual([OTHER]);
  });

  test("New chat in project shows even without edit rights", () => {
    const html = renderToStaticMarkup(
      <ProjectsView projects={[project()]} onStartChatInProject={noop} />,
    );
    expect(html).toContain(">New chat in project<");
    expect(html).not.toContain(">New project<");
  });
});
