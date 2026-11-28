import type {
  MemoryDto,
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
  sensitiveTopicsEnabled: false,
  preferencesJson: {},
  updatedAt: null,
};

/** Only the fields the user actually changed, so a PATCH never clobbers concurrent edits. */
export function personalizationPatch(
  saved: PersonalizationDto,
  draft: PersonalizationDto,
): PatchPersonalizationRequest {
  const patch: PatchPersonalizationRequest = {};
  if (draft.displayRole !== saved.displayRole) patch.displayRole = draft.displayRole;
  if (draft.stylePreferences !== saved.stylePreferences) {
    patch.stylePreferences = draft.stylePreferences;
  }
  if (draft.memoryEnabled !== saved.memoryEnabled) patch.memoryEnabled = draft.memoryEnabled;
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

/** Adds a memory and returns the list with it first (the server orders newest first). */
export async function addMemory(
  api: RantaiApi,
  list: readonly MemoryDto[],
  content: string,
): Promise<MemoryDto[]> {
  const text = content.trim();
  if (!text) return [...list];
  const created = await api.createMemory({ content: text });
  return [created, ...list];
}

export async function removeMemory(
  api: RantaiApi,
  list: readonly MemoryDto[],
  id: string,
): Promise<MemoryDto[]> {
  await api.deleteMemory(id);
  return list.filter((m) => m.id !== id);
}
