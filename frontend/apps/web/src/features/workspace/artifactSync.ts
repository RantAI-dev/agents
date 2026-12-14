// Which Prism version each artifact card of a chat stands for. The server saves the artifacts of an
// answer when it finishes; here the cards only ask it which version that was, or to save one again.

import { ApiRequestError } from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";
import type { ParsedArtifact } from "./artifacts";

export interface ArtifactOccurrence {
  prismId: string;
  version: number;
}

export interface ArtifactRegistry {
  /** Binding key (a tag id, or a message-scoped key for anything without its own) → its Prism. */
  slugs: Record<string, string>;
  /** `messageId#ordinal` → the exact version that card saved. */
  seen: Record<string, ArtifactOccurrence>;
}

export const EMPTY_REGISTRY: ArtifactRegistry = { slugs: {}, seen: {} };

export function occurrenceKey(messageId: string, ordinal: number): string {
  return `${messageId}#${ordinal}`;
}

/** The Prism has versions made elsewhere that this answer lacks; nothing was saved. */
export class NewerVersionError extends Error {
  override name = "NewerVersionError";
}

/** The tag id a Prism was created from, for "Fix with AI" prompts that must reuse it. */
export function slugForPrism(registry: ArtifactRegistry, prismId: string): string | null {
  for (const [key, id] of Object.entries(registry.slugs)) {
    if (id === prismId) return key.includes(":") ? null : key;
  }
  return null;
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
    const occurrence = { prismId: saved.prismId, version: saved.occurrence.version };
    return {
      occurrence,
      registry: {
        slugs: { ...registry.slugs, [saved.bindingKey]: saved.prismId },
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
  const { bindings, occurrences } = await api.getChatPrismRegistry(chatId);
  const registry: ArtifactRegistry = { slugs: {}, seen: {} };
  for (const b of bindings) {
    if (b.status !== "failed") registry.slugs[b.bindingKey] = b.prismId;
  }
  for (const o of occurrences) {
    if (o.status === "failed") continue;
    registry.seen[occurrenceKey(o.messageId, o.ordinal)] = {
      prismId: o.prismId,
      version: o.version,
    };
  }
  return registry;
}
