// Which Prism version each artifact card of a chat stands for. The server saves the artifacts of an
// answer when it finishes; here the cards only ask it which version that was, or to save one again.

import { ApiRequestError, type ChatPrismOccurrenceDto } from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";
import type { ParsedArtifact } from "./artifacts";

/** The server checks a version after saving it, and repairs a broken answer once. */
export type ArtifactCheck = "checking" | "fixing" | "broken";

export interface ArtifactOccurrence {
  prismId: string;
  version: number;
  check?: ArtifactCheck | undefined;
  /** It failed its check and no repair has begun; one may be about to. */
  unrepaired?: boolean | undefined;
}

export interface ArtifactRegistry {
  /** `messageId#ordinal` → the exact version that card saved. */
  seen: Record<string, ArtifactOccurrence>;
}

export const EMPTY_REGISTRY: ArtifactRegistry = { seen: {} };

export function occurrenceKey(messageId: string, ordinal: number): string {
  return `${messageId}#${ordinal}`;
}

/** The Prism has versions made elsewhere that this answer lacks; nothing was saved. */
export class NewerVersionError extends Error {
  override name = "NewerVersionError";
}

function occurrenceOf(o: ChatPrismOccurrenceDto): ArtifactOccurrence {
  const { prismId, version, validationStatus, repairStatus } = o;
  if (repairStatus === "repairing") return { prismId, version, check: "fixing" };
  if (validationStatus === "checking") return { prismId, version, check: "checking" };
  if (validationStatus !== "invalid") return { prismId, version };
  return { prismId, version, check: "broken", ...(repairStatus ? {} : { unrepaired: true }) };
}

export interface SavedCard {
  registry: ArtifactRegistry;
  occurrence: ArtifactOccurrence;
}

/**
 * The version a stored answer's artifact was saved as, saving it now when it was not. Repeating it
 * changes nothing. `replaceNewer`: the person chose this answer over the versions saved since.
 */
export async function saveArtifact(
  api: RantaiApi,
  registry: ArtifactRegistry,
  chatId: string,
  messageId: string,
  ordinal: number,
  artifact: ParsedArtifact,
  replaceNewer = false,
): Promise<SavedCard> {
  const { kind, language, title, body, origin } = artifact;
  try {
    const saved = await api.saveChatPrism(chatId, {
      messageId,
      ordinal,
      replaceNewer,
      ...(origin === "fence" ? { fence: { kind, language, title, body } } : {}),
    });
    const occurrence = occurrenceOf(saved.occurrence);
    return {
      occurrence,
      registry: {
        seen: { ...registry.seen, [occurrenceKey(messageId, ordinal)]: occurrence },
      },
    };
  } catch (err) {
    if (err instanceof ApiRequestError && err.status === 409) {
      throw new NewerVersionError("This Prism has newer versions.");
    }
    throw err;
  }
}

/** What the server has saved for a chat. A deleted Prism is left out, so its card saves anew. */
export async function loadRegistry(api: RantaiApi, chatId: string): Promise<ArtifactRegistry> {
  const { occurrences } = await api.getChatPrismRegistry(chatId);
  const registry: ArtifactRegistry = { seen: {} };
  for (const o of occurrences) {
    if (o.status === "failed") continue;
    registry.seen[occurrenceKey(o.messageId, o.ordinal)] = occurrenceOf(o);
  }
  return registry;
}

export interface ChangedCheck {
  from: ArtifactOccurrence;
  to: ArtifactOccurrence;
}

/** The cards whose check ended, or whose version a repair replaced, between two loads. */
export function changedChecks(before: ArtifactRegistry, after: ArtifactRegistry): ChangedCheck[] {
  return Object.entries(after.seen).flatMap(([key, to]) => {
    const from = before.seen[key];
    if (!from || from.prismId !== to.prismId) return [];
    return from.version === to.version && from.check === to.check ? [] : [{ from, to }];
  });
}
