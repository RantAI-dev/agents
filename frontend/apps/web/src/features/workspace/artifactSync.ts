// Persists chat artifacts as Prisms: the first occurrence of a slug in a chat creates the Prism,
// every later occurrence with a changed body saves the next version under an optimistic lock, so
// iterating in chat builds v1 → v2 → v3 of one Prism instead of a pile of copies.

import { ApiRequestError } from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";
import {
  PrismConflictError,
  entryFileFor,
  manifestFor,
  saveVersion,
  sha256Hex,
} from "../prisms/prismModel";
import type { ParsedArtifact } from "./artifacts";

export interface ArtifactBinding {
  prismId: string;
  kind: ParsedArtifact["kind"];
  latestVersion: number;
  /** SHA-256 of the latest body, so an unchanged repeat does not mint a new version. */
  sha: string;
  /** Body digest → the version holding it, so a reopened chat re-links old cards exactly. */
  shas?: Record<string, number>;
}

export interface ArtifactOccurrence {
  prismId: string;
  version: number;
  /** Binding slug that produced this occurrence, guarding against stale message-ID collisions. */
  slug?: string | undefined;
}

export interface ArtifactRegistry {
  /** Binding key (slug, or message-scoped key for raw fences) → its Prism. */
  slugs: Record<string, ArtifactBinding>;
  /** `messageId#ordinal` → the exact version that card saved. */
  seen: Record<string, ArtifactOccurrence>;
}

export const EMPTY_REGISTRY: ArtifactRegistry = { slugs: {}, seen: {} };

const LEGACY_LOCAL_OCC = /^[au]-\d+#/;

export function occurrenceKey(messageId: string, ordinal: number): string {
  return `${messageId}#${ordinal}`;
}

/** Tag slugs are chat-wide; a raw fence only ever versions itself. */
export function bindingKey(messageId: string, artifact: ParsedArtifact): string {
  return artifact.origin === "fence" ? `${messageId}:${artifact.slug}` : artifact.slug;
}

/** Returns a cached occurrence only when it still matches this artifact's slug & Prism binding. */
export function validSeenOccurrence(
  registry: ArtifactRegistry,
  messageId: string,
  ordinal: number,
  artifact: ParsedArtifact,
): ArtifactOccurrence | undefined {
  const occ = occurrenceKey(messageId, ordinal);
  if (LEGACY_LOCAL_OCC.test(occ)) return undefined;
  const known = registry.seen[occ];
  if (!known) return undefined;
  const key = bindingKey(messageId, artifact);
  if (known.slug && known.slug !== key) return undefined;
  const bound = registry.slugs[key];
  if (bound && bound.prismId !== known.prismId) return undefined;
  return known;
}

/** The slug a Prism was created from, for "Fix with AI" prompts that must reuse it. */
export function slugForPrism(registry: ArtifactRegistry, prismId: string): string | null {
  for (const [key, b] of Object.entries(registry.slugs)) {
    if (b.prismId === prismId) return key.includes(":") ? null : key;
  }
  return null;
}

async function createArtifactPrism(
  api: RantaiApi,
  artifact: ParsedArtifact,
  sha: string,
): Promise<ArtifactBinding> {
  const created = await api.createPrism({
    title: artifact.title,
    kind: artifact.kind,
    bodyContent: artifact.body,
    entryFile: entryFileFor(artifact.kind, artifact.language),
    files: await manifestFor(artifact.kind, artifact.body, artifact.language),
  });
  const latestVersion = created.latestVersion || 1;
  return {
    prismId: created.id,
    kind: artifact.kind,
    latestVersion,
    sha,
    shas: { [sha]: latestVersion },
  };
}

function isGone(err: unknown): boolean {
  return err instanceof ApiRequestError && (err.status === 404 || err.status === 403);
}

async function nextVersion(
  api: RantaiApi,
  binding: ArtifactBinding,
  artifact: ParsedArtifact,
  sha: string,
): Promise<ArtifactBinding> {
  const save = (expectedBaseVersion: number) =>
    saveVersion(api, binding.prismId, artifact.kind, artifact.body, {
      expectedBaseVersion,
      language: artifact.language,
    });
  try {
    const v = await save(binding.latestVersion);
    return withVersion(binding, v.version, sha);
  } catch (err) {
    if (!(err instanceof PrismConflictError)) throw err;
    // Someone saved in the studio meanwhile: the chat's newer answer still lands on top.
    const detail = await api.getPrism(binding.prismId);
    const v = await save(detail.prism.latestVersion);
    return withVersion(binding, v.version, sha);
  }
}

function withVersion(binding: ArtifactBinding, version: number, sha: string): ArtifactBinding {
  return { ...binding, latestVersion: version, sha, shas: { ...binding.shas, [sha]: version } };
}

export interface PersistResult {
  registry: ArtifactRegistry;
  occurrence: ArtifactOccurrence;
}

/** Saves one completed artifact card; idempotent per `messageId#ordinal`. */
export async function persistArtifact(
  api: RantaiApi,
  registry: ArtifactRegistry,
  messageId: string,
  ordinal: number,
  artifact: ParsedArtifact,
  chatId?: string | null,
): Promise<PersistResult> {
  const occ = occurrenceKey(messageId, ordinal);
  const key = bindingKey(messageId, artifact);
  const sha = await sha256Hex(artifact.body);
  const known = validSeenOccurrence(registry, messageId, ordinal, artifact);
  if (known) {
    const bound = registry.slugs[key];
    const shaMatches = !bound || bound.shas?.[sha] === known.version || bound.sha === sha;
    if (shaMatches) {
      return { registry, occurrence: { prismId: known.prismId, version: known.version } };
    }
  }
  const bound = registry.slugs[key];
  let binding: ArtifactBinding;
  let version: number | null = null;
  if (!bound || bound.kind !== artifact.kind) {
    binding = await createArtifactPrism(api, artifact, sha);
  } else if (bound.shas?.[sha] !== undefined || bound.sha === sha) {
    binding = bound;
    version = bound.shas?.[sha] ?? bound.latestVersion;
  } else {
    try {
      binding = await nextVersion(api, bound, artifact, sha);
    } catch (err) {
      if (!isGone(err)) throw err;
      binding = await createArtifactPrism(api, artifact, sha);
    }
  }
  const occurrence = { prismId: binding.prismId, version: version ?? binding.latestVersion };
  const storedOccurrence: ArtifactOccurrence = { ...occurrence, slug: key };
  if (chatId) {
    void api
      .upsertChatPrismOccurrence(chatId, {
        messageId,
        ordinal,
        slug: key,
        prismId: occurrence.prismId,
        kind: artifact.kind,
        version: occurrence.version,
        contentSha256: sha,
      })
      .catch(() => undefined);
  }
  return {
    occurrence,
    registry: {
      slugs: { ...registry.slugs, [key]: binding },
      seen: { ...registry.seen, [occ]: storedOccurrence },
    },
  };
}

/** Hydrates durable server-side `(chat, slug)` and occurrence bindings so reopening a chat on
 * another device re-links every artifact card without creating duplicate Prisms. */
export async function hydrateRegistryFromServer(
  api: RantaiApi,
  chatId: string,
  local: ArtifactRegistry,
): Promise<ArtifactRegistry> {
  try {
    const remote = await api.getChatPrismRegistry(chatId);
    const slugs: Record<string, ArtifactBinding> = { ...local.slugs };
    for (const b of remote.bindings) {
      const existing = slugs[b.slug];
      if (!existing || b.latestVersion >= existing.latestVersion) {
        slugs[b.slug] = {
          prismId: b.prismId,
          kind: b.kind as ParsedArtifact["kind"],
          latestVersion: b.latestVersion,
          sha: b.latestSha256,
          shas: {
            ...existing?.shas,
            ...(b.latestSha256 ? { [b.latestSha256]: b.latestVersion } : {}),
          },
        };
      }
    }
    const seen: Record<string, ArtifactOccurrence> = {};
    for (const [k, v] of Object.entries(local.seen)) {
      if (!LEGACY_LOCAL_OCC.test(k)) seen[k] = v;
    }
    for (const o of remote.occurrences) {
      const k = occurrenceKey(o.messageId, o.ordinal);
      if (!LEGACY_LOCAL_OCC.test(k)) {
        seen[k] = { prismId: o.prismId, version: o.version, slug: o.slug };
      }
      const bound = slugs[o.slug];
      if (bound && o.contentSha256) {
        bound.shas = { ...bound.shas, [o.contentSha256]: o.version };
      }
    }
    return { slugs, seen };
  } catch {
    return local;
  }
}

const STORAGE_PREFIX = "rantai.artifacts.";

function storage(): Storage | null {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    return null;
  }
}

/** Bindings survive a reload, so reopening a chat re-links its cards instead of duplicating. */
export function loadRegistry(chatId: string): ArtifactRegistry {
  try {
    const raw = storage()?.getItem(STORAGE_PREFIX + chatId);
    if (!raw) return EMPTY_REGISTRY;
    const value = JSON.parse(raw) as Partial<ArtifactRegistry>;
    const seen: Record<string, ArtifactOccurrence> = {};
    for (const [k, v] of Object.entries(value.seen ?? {})) {
      if (!LEGACY_LOCAL_OCC.test(k)) seen[k] = v;
    }
    return { slugs: value.slugs ?? {}, seen };
  } catch {
    return EMPTY_REGISTRY;
  }
}

export function saveRegistry(chatId: string, registry: ArtifactRegistry): void {
  try {
    storage()?.setItem(STORAGE_PREFIX + chatId, JSON.stringify(registry));
  } catch {
    // Storage is a convenience: without it cards re-link on the next save instead.
  }
}
