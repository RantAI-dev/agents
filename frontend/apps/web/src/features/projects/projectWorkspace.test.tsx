import { describe, expect, test } from "bun:test";
import type { ProjectDetailDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { json, mockApi } from "../../lib/testing";
import { ProjectsView } from "../workspace/ProjectsView";
import { ProjectContextModal } from "./ProjectContextModal";
import { ProjectInstructionsModal } from "./ProjectInstructionsModal";
import { ProjectMemoryModal } from "./ProjectMemoryModal";
import { ProjectShareModal } from "./ProjectShareModal";
import { formatBytes, projectContextSummary, roleLabel, visibilityLabel } from "./projectHelpers";

const noop = () => undefined;

function sampleDetail(over: Partial<ProjectDetailDto> = {}): ProjectDetailDto {
  return {
    id: "0193b5c2-0000-7000-8000-0000000000p1",
    name: "piaa",
    description: "GTM and proposal workspace",
    instructions: "Act as PMM + Sales Engineer.",
    createdAt: "2026-11-28T08:00:00.000Z",
    updatedAt: "2026-11-28T08:00:00.000Z",
    ownedByMe: true,
    canView: true,
    canEdit: true,
    canManageAccess: true,
    useAccountMemory: true,
    visibility: "private",
    orgUnitId: null,
    orgUnitName: null,
    fileCount: 2,
    kbCount: 1,
    totalTokens: 3000,
    capacityLimitTokens: 100000,
    capacityPercent: 3,
    ...over,
  };
}

describe("project workspace helpers and modals", () => {
  test("formats file sizes, context summary, visibility, and roles", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(2048)).toBe("2.0 KB");
    expect(formatBytes(5 * 1024 * 1024)).toBe("5.0 MB");
    expect(projectContextSummary({ fileCount: 2, kbCount: 0 })).toBe("2 files");
    expect(projectContextSummary({ fileCount: 1, kbCount: 2 })).toBe("1 file · 2 KBs");
    expect(visibilityLabel({ visibility: "workspace" })).toBe("Workspace");
    expect(visibilityLabel({ visibility: "shared" })).toBe("Shared");
    expect(visibilityLabel({ visibility: "private" })).toBe("Private");
    expect(roleLabel("admin")).toBe("Admin");
    expect(roleLabel("edit")).toBe("Can edit");
    expect(roleLabel("view")).toBe("Can view");
  });

  test("Instructions modal renders editable form vs view-only state", () => {
    const { api } = mockApi(() => json({}));
    const editable = renderToStaticMarkup(
      <ProjectInstructionsModal
        api={api}
        project={sampleDetail()}
        onClose={noop}
        onSaved={noop}
        onOpenAccountSettings={noop}
      />,
    );
    expect(editable).toContain("Set project instructions");
    expect(editable).toContain("Save instructions");
    expect(editable).toContain("Act as PMM + Sales Engineer.");

    const readOnly = renderToStaticMarkup(
      <ProjectInstructionsModal
        api={api}
        project={sampleDetail({ canEdit: false })}
        onClose={noop}
        onSaved={noop}
      />,
    );
    expect(readOnly).toContain("view-only access");
    expect(readOnly).not.toContain("Save instructions");
  });

  test("Context modal renders Add button, search, and capacity footer", () => {
    const { api } = mockApi(() => json({ data: [], capacityPercent: 0 }));
    const html = renderToStaticMarkup(
      <ProjectContextModal api={api} project={sampleDetail()} onClose={noop} onChanged={noop} />,
    );
    expect(html).toContain(">Context<");
    expect(html).toContain(">Add<");
    expect(html).toContain("of project capacity used");
  });

  test("Memory modal renders Use account memory toggle and View account memory link", () => {
    const { api } = mockApi(() => json({ data: [] }));
    const html = renderToStaticMarkup(
      <ProjectMemoryModal
        api={api}
        project={sampleDetail({ useAccountMemory: true })}
        onClose={noop}
        onUpdated={noop}
        onViewAccountMemory={noop}
      />,
    );
    expect(html).toContain("Use account memory");
    expect(html).toContain('aria-checked="true"');
    expect(html).toContain("View account memory");
  });

  test("Share modal communicates privacy boundary and General access", () => {
    const { api } = mockApi(() => json({ data: [], ownerUserId: "u1", tenantId: "t1" }));
    const html = renderToStaticMarkup(
      <ProjectShareModal api={api} project={sampleDetail()} onClose={noop} onChanged={noop} />,
    );
    expect(html).toContain("General access");
    expect(html).toContain("Individual chats and personal memories remain private");
    expect(html).toContain("Invite a teammate by email or pick a group");
  });

  test("ProjectsView opens project workspace when onOpenProject is provided", () => {
    const { api } = mockApi(() => json({}));
    const html = renderToStaticMarkup(
      <ProjectsView
        projects={[sampleDetail({ visibility: "shared", orgUnitId: "ou-1" })]}
        api={api}
        onOpenProject={noop}
      />,
    );
    expect(html).toContain('aria-label="Open piaa"');
    expect(html).toContain(">Shared<");
    expect(html).toContain(">Group<");
    expect(html).toContain(">2 files<");
  });
});
