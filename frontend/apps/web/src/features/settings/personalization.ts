import type {
  CreateMemoryRequest,
  MemoryCommandResponse,
  MemoryDto,
  MemorySection,
  PatchMemoryRequest,
  PatchPersonalizationRequest,
  PersonalizationDto,
} from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";

export const DEFAULT_PERSONALIZATION: PersonalizationDto = {
  displayRole: "",
  nickname: "",
  workType: "",
  stylePreferences: "",
  memoryEnabled: true,
  memoryPaused: false,
  referencePastChatsEnabled: true,
  sensitiveTopicsEnabled: false,
  preferencesJson: {},
  updatedAt: null,
};

export const MEMORY_SECTIONS: readonly {
  key: Exclude<MemorySection, "projects">;
  label: string;
  hint: string;
}[] = [
  { key: "you", label: "You", hint: "Profile and response preferences" },
  { key: "topics", label: "Topics", hint: "Workflows, style, and tooling" },
  { key: "areas", label: "Areas", hint: "Ongoing initiatives and domains" },
  { key: "people", label: "People", hint: "Team members and stakeholders" },
];

/** Only the fields the user actually changed, so a PATCH never clobbers concurrent edits. */
export function personalizationPatch(
  saved: PersonalizationDto,
  draft: PersonalizationDto,
): PatchPersonalizationRequest {
  const patch: PatchPersonalizationRequest = {};
  if (draft.nickname !== saved.nickname) patch.nickname = draft.nickname;
  if (draft.workType !== saved.workType) patch.workType = draft.workType;
  if (draft.displayRole !== saved.displayRole) patch.displayRole = draft.displayRole;
  if (draft.stylePreferences !== saved.stylePreferences) {
    patch.stylePreferences = draft.stylePreferences;
  }
  if (draft.memoryEnabled !== saved.memoryEnabled) patch.memoryEnabled = draft.memoryEnabled;
  if (draft.memoryPaused !== saved.memoryPaused) patch.memoryPaused = draft.memoryPaused;
  if (draft.referencePastChatsEnabled !== saved.referencePastChatsEnabled) {
    patch.referencePastChatsEnabled = draft.referencePastChatsEnabled;
  }
  if (draft.sensitiveTopicsEnabled !== saved.sensitiveTopicsEnabled) {
    patch.sensitiveTopicsEnabled = draft.sensitiveTopicsEnabled;
  }
  return patch;
}

export async function savePersonalization(
  api: RantaiApi,
  saved: PersonalizationDto,
  draft: PersonalizationDto,
): Promise<PersonalizationDto> {
  const patch = personalizationPatch(saved, draft);
  if (Object.keys(patch).length === 0) return saved;
  return api.updatePersonalization(patch);
}

/** Adds a memory (accepts plain text or full structured card request) and prepends/replaces it. */
export async function addMemory(
  api: RantaiApi,
  list: readonly MemoryDto[],
  input: string | CreateMemoryRequest,
): Promise<MemoryDto[]> {
  const req: CreateMemoryRequest =
    typeof input === "string"
      ? { content: input.trim() }
      : { ...input, content: input.content.trim() };
  if (!req.content) return [...list];
  const created = await api.createMemory(req);
  return [created, ...list.filter((m) => m.id !== created.id)];
}

export async function editMemory(
  api: RantaiApi,
  list: readonly MemoryDto[],
  id: string,
  patch: PatchMemoryRequest,
): Promise<MemoryDto[]> {
  const updated = await api.updateMemory(id, patch);
  return list.map((m) => (m.id === id ? updated : m));
}

export async function removeMemory(
  api: RantaiApi,
  list: readonly MemoryDto[],
  id: string,
): Promise<MemoryDto[]> {
  await api.deleteMemory(id);
  return list.filter((m) => m.id !== id);
}

export async function sendMemoryCommand(
  api: RantaiApi,
  instruction: string,
  projectId?: string,
): Promise<MemoryCommandResponse | null> {
  const trimmed = instruction.trim();
  if (!trimmed) return null;
  return api.runMemoryCommand({
    instruction: trimmed,
    ...(projectId ? { projectId } : {}),
  });
}

export interface ProjectMemoryGroup {
  projectId: string;
  projectName: string;
  items: MemoryDto[];
}

export interface GroupedMemories {
  bySection: Record<Exclude<MemorySection, "projects">, MemoryDto[]>;
  projects: ProjectMemoryGroup[];
}

/** Groups memories into Claude's 5 structured sections: You, Topics, Areas, People, Projects. */
export function groupMemories(items: readonly MemoryDto[]): GroupedMemories {
  const bySection: Record<Exclude<MemorySection, "projects">, MemoryDto[]> = {
    you: [],
    topics: [],
    areas: [],
    people: [],
  };
  const projMap = new Map<string, ProjectMemoryGroup>();
  for (const item of items) {
    if (item.section === "projects" && item.projectId) {
      const existing = projMap.get(item.projectId);
      if (existing) {
        existing.items.push(item);
      } else {
        projMap.set(item.projectId, {
          projectId: item.projectId,
          projectName: item.projectName?.trim() || "Project",
          items: [item],
        });
      }
    } else if (item.section !== "projects") {
      bySection[item.section].push(item);
    }
  }
  const projects = [...projMap.values()].sort((a, b) => a.projectName.localeCompare(b.projectName));
  return { bySection, projects };
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/** Formats ISO timestamp as `"Updated Nov 15"` matching Claude's memory table. */
export function formatUpdatedShort(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "Updated";
  const m = MONTHS[d.getUTCMonth()] ?? "";
  return `Updated ${m} ${d.getUTCDate()}`;
}
