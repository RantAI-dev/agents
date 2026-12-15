// Which Prism version each artifact card of a chat stands for. The server saves the artifacts of an
// answer when it finishes; here the cards only ask it which version that was, or to save one again.

import { ApiRequestError, type ChatPrismOccurrenceDto } from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";
import type { ParsedArtifact } from "./artifacts";

/** The server checks a version after saving it, and repairs a broken answer once. */
export type ArtifactCheck = "checking" | "fixing" | "broken" | "unchecked";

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
  /** `messageId#ordinal` → the newer head the answer lost to; nothing was saved for it. */
  conflicts: Record<string, number>;
}

export const EMPTY_REGISTRY: ArtifactRegistry = { seen: {}, conflicts: {} };

export function occurrenceKey(messageId: string, ordinal: number): string {
  return `${messageId}#${ordinal}`;
}

/** The Prism has versions made elsewhere that this answer lacks; nothing was saved. */
export class NewerVersionError extends Error {
  override name = "NewerVersionError";
  /** The head a deliberate overwrite must name, when the server said. */
  readonly latestVersion: number | null;
  constructor(latestVersion: number | null) {
    super("This Prism has newer versions.");
    this.latestVersion = latestVersion;
  }
}

/** Why the server keeps an answer's artifact out of the Prism, unless the person insists. */
export type UnsavedReason = "draft" | "cut-off" | "placeholder";

export class NotSavedError extends Error {
  override name = "NotSavedError";
  readonly reason: UnsavedReason;
  constructor(reason: UnsavedReason) {
    super(`Not saved: ${reason}.`);
    this.reason = reason;
  }
}

export interface SaveChoice {
  /** The person chose this answer over the versions saved since: the head they saw. */
  replace?: number | undefined;
  /** The person chose to keep a cut-off answer's artifact as it is. */
  keepIncomplete?: boolean | undefined;
}

function occurrenceOf(o: ChatPrismOccurrenceDto): ArtifactOccurrence {
  const { prismId, version, validationStatus, repairStatus } = o;
  if (repairStatus === "repairing") return { prismId, version, check: "fixing" };
  // Queued or running: both still end in a result, so the card keeps asking.
  if (validationStatus === "checking" || validationStatus === "pending") {
    return { prismId, version, check: "checking" };
  }
  if (validationStatus === "unavailable") return { prismId, version, check: "unchecked" };
  if (validationStatus !== "invalid") return { prismId, version };
  return { prismId, version, check: "broken", ...(repairStatus ? {} : { unrepaired: true }) };
}

export interface SavedCard {
  registry: ArtifactRegistry;
  occurrence: ArtifactOccurrence;
}

/**
 * The version a stored answer's artifact was saved as, saving it now when it was not. Repeating it
 * changes nothing. `choice` carries what the person decided when the server held a save back.
 */
export async function saveArtifact(
  api: RantaiApi,
  registry: ArtifactRegistry,
  chatId: string,
  messageId: string,
  ordinal: number,
  artifact: ParsedArtifact,
  choice: SaveChoice = {},
): Promise<SavedCard> {
  const { kind, language, title, body, origin } = artifact;
  const key = occurrenceKey(messageId, ordinal);
  try {
    const saved = await api.saveChatPrism(chatId, {
      messageId,
      ordinal,
      ...(choice.replace !== undefined
        ? { replaceNewer: true, expectedVersion: choice.replace }
        : {}),
      ...(choice.keepIncomplete ? { keepIncomplete: true } : {}),
      ...(origin === "fence" ? { fence: { kind, language, title, body } } : {}),
    });
    const occurrence = occurrenceOf(saved.occurrence);
    const { [key]: _resolved, ...conflicts } = registry.conflicts;
    return { occurrence, registry: { seen: { ...registry.seen, [key]: occurrence }, conflicts } };
  } catch (err) {
    if (!(err instanceof ApiRequestError)) throw err;
    // The answer still holds a turn's placeholder for hidden data, and the original is gone.
    if (err.code === "prism_placeholder_unrestored") throw new NotSavedError("placeholder");
    if (err.status !== 409) throw err;
    if (err.code === "prism_draft_not_saved") throw new NotSavedError("draft");
    if (err.code === "prism_answer_truncated") throw new NotSavedError("cut-off");
    const latest = err.details.latestVersion;
    throw new NewerVersionError(typeof latest === "number" ? latest : null);
  }
}

/** What the server has saved for a chat. A deleted Prism is left out, so its card saves anew. */
export async function loadRegistry(api: RantaiApi, chatId: string): Promise<ArtifactRegistry> {
  const { occurrences } = await api.getChatPrismRegistry(chatId);
  const registry: ArtifactRegistry = { seen: {}, conflicts: {} };
  for (const o of occurrences) {
    if (o.status === "failed") continue;
    const key = occurrenceKey(o.messageId, o.ordinal);
    // A conflict row names the head the answer lost to, not a version it saved.
    if (o.outcome === "conflict") registry.conflicts[key] = o.version;
    else registry.seen[key] = occurrenceOf(o);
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
