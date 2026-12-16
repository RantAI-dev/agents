import type { ChatPrismOccurrenceDto, PrismIntent } from "@rantai/api-client";
import { useCallback, useEffect, useRef, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import type { CanvasTarget } from "../prisms/PrismCanvasPane";
import { prismsEnabled } from "../settings/preferences";
import { type ArtifactCardState, IDLE_CARD } from "./ArtifactCard";
import {
  type ArtifactOccurrence,
  type ArtifactRegistry,
  EMPTY_REGISTRY,
  NewerVersionError,
  NotSavedError,
  type SaveChoice,
  type UnsavedReason,
  changedChecks,
  occurrenceKey,
  saveArtifact,
} from "./artifactSync";
import { type ParsedArtifact, splitArtifacts } from "./artifacts";
import { type ChatThread, type ThreadMessage, turnPrismsEnabled } from "./chatThread";

export interface ChatArtifacts {
  target: CanvasTarget | null;
  /** Bumped after each save so an open canvas refetches its versions. */
  reloadKey: number;
  stateFor: (messageId: string, ordinal: number, artifact: ParsedArtifact) => ArtifactCardState;
  open: (messageId: string, ordinal: number, artifact: ParsedArtifact) => void;
  /** Saves an answer on top of versions made elsewhere since, as the person asked. */
  replaceNewer: (messageId: string, ordinal: number, artifact: ParsedArtifact) => void;
  /** Saves the artifact of a cut-off answer as it stands, as the person asked. */
  keepIncomplete: (messageId: string, ordinal: number, artifact: ParsedArtifact) => void;
  openPrism: (prismId: string, version: number | null) => void;
  selectVersion: (prismId: string, version: number) => void;
  close: () => void;
}

const CHECK_EVERY_MS = 2000;
/** A repair of a broken version begins within this many asks, or not at all. */
const REPAIR_STARTS_WITHIN = 5;

interface Pending {
  /** The stored answer's id. */
  messageId: string;
  ordinal: number;
  artifact: ParsedArtifact;
}

function without(set: ReadonlySet<string>, key: string): ReadonlySet<string> {
  return set.has(key) ? new Set([...set].filter((k) => k !== key)) : set;
}

function dropKey<V>(map: ReadonlyMap<string, V>, key: string): ReadonlyMap<string, V> {
  if (!map.has(key)) return map;
  const next = new Map(map);
  next.delete(key);
  return next;
}

function withKey<V>(map: ReadonlyMap<string, V>, key: string, value: V): ReadonlyMap<string, V> {
  return new Map(map).set(key, value);
}

export interface SeenIdentity {
  kind?: string | null | undefined;
  slug?: string | null | undefined;
  tagId?: string | null | undefined;
  /** Exact body confirmed for this occurrence in the current session, if known. */
  body?: string | null | undefined;
  /** Manifest digest reported by the server registry, when available. */
  contentSha256?: string | null | undefined;
}

export interface SeenMatchOptions {
  /** Require an exact body match for raw-fence artifacts before opening from `registry.seen`. */
  verifyFence?: boolean | undefined;
}

interface RegistryState {
  registry: ArtifactRegistry;
  identities: Record<string, SeenIdentity>;
}

const EMPTY_STATE: RegistryState = { registry: EMPTY_REGISTRY, identities: {} };

/**
 * Verifies a cached `registry.seen` entry matches the clicked artifact before opening it directly.
 * When kind, explicit tag identity, or fence body disagrees, callers fall through to save.
 */
export function seenMatchesArtifact(
  seen: SeenIdentity | undefined,
  artifact: Pick<ParsedArtifact, "kind" | "slug" | "unnamed" | "origin"> & {
    body?: string | undefined;
    contentSha256?: string | undefined;
  },
  options: SeenMatchOptions = {},
): boolean {
  const isFence = artifact.origin === "fence" || artifact.slug.startsWith("fence-");
  if (!seen) return !(options.verifyFence && isFence);
  if (seen.kind && seen.kind !== artifact.kind) return false;
  if (
    seen.contentSha256 &&
    artifact.contentSha256 &&
    seen.contentSha256 !== artifact.contentSha256
  ) {
    return false;
  }
  if (seen.body != null && artifact.body !== undefined && seen.body !== artifact.body) {
    return false;
  }
  const recordedId =
    seen.tagId ?? (seen.slug && !seen.slug.startsWith("prism:") ? seen.slug : null);
  if (
    artifact.origin === "tag" &&
    !artifact.unnamed &&
    recordedId &&
    recordedId !== artifact.slug
  ) {
    return false;
  }
  if (isFence) {
    if (recordedId && !recordedId.startsWith("fence-") && recordedId !== artifact.slug) {
      return false;
    }
    // Same-kind fences can drift in ordinal; never open directly from registry.seen without
    // an exact body match from this session—fall through to server digest-checked replay.
    if (options.verifyFence) {
      return seen.body != null && artifact.body !== undefined && seen.body === artifact.body;
    }
  }
  return true;
}

function occurrenceOf(o: ChatPrismOccurrenceDto): ArtifactOccurrence {
  const { prismId, version, validationStatus, repairStatus } = o;
  if (repairStatus === "repairing") return { prismId, version, check: "fixing" };
  if (validationStatus === "checking" || validationStatus === "pending") {
    return { prismId, version, check: "checking" };
  }
  if (validationStatus === "unavailable") return { prismId, version, check: "unchecked" };
  if (validationStatus !== "invalid") return { prismId, version };
  return { prismId, version, check: "broken", ...(repairStatus ? {} : { unrepaired: true }) };
}

async function fetchRegistryState(api: RantaiApi, chatId: string): Promise<RegistryState> {
  const { bindings = [], occurrences } = await api.getChatPrismRegistry(chatId);
  const kindByPrism = new Map<string, string>();
  for (const b of bindings) kindByPrism.set(b.prismId, b.kind);
  const registry: ArtifactRegistry = { seen: {}, conflicts: {} };
  const identities: Record<string, SeenIdentity> = {};
  for (const o of occurrences) {
    if (o.status === "failed") continue;
    const key = occurrenceKey(o.messageId, o.ordinal);
    if (o.outcome === "conflict") registry.conflicts[key] = o.version;
    else {
      registry.seen[key] = occurrenceOf(o);
      identities[key] = {
        kind: kindByPrism.get(o.prismId),
        slug: o.slug,
        contentSha256: o.contentSha256,
      };
    }
  }
  return { registry, identities };
}

export interface ArtifactLifecycleOptions {
  /** Allow a single qualifying raw fence when the turn has an explicit `prismIntent`. */
  fences?: boolean | undefined;
}

/** The explicit `prismIntent` of the user turn that asked for `assistantId`, if any. */
export function turnPrismIntent(
  messages: ChatThread["messages"],
  assistantId: string,
): PrismIntent | undefined {
  const idx = messages.findIndex((m) => m.id === assistantId);
  for (let i = idx - 1; i >= 0; i -= 1) {
    const m = messages[i];
    if (m?.role === "user") return m.prismIntent;
  }
  return undefined;
}

/** Raw-fence auto-save only applies to explicit `create` turns, matching server `turn_store`. */
export function allowsFenceAutoSave(
  messages: ChatThread["messages"],
  assistantId: string,
): boolean {
  const intent = turnPrismIntent(messages, assistantId);
  return Boolean(intent && "create" in intent);
}

/** Builds the save choice for replacing a newer Prism version, preserving cut-off confirmation. */
export function replaceSaveChoice(newer: number | null, keepIncomplete: boolean): SaveChoice {
  return {
    ...(newer !== null ? { replace: newer } : {}),
    ...(keepIncomplete ? { keepIncomplete: true } : {}),
  };
}

export type OpenAction =
  | { kind: "prism"; prismId: string; version: number }
  | { kind: "draft"; unsaved: boolean }
  | { kind: "persist" };

/** Decides whether clicking a card opens a cached Prism, a local draft, or replays via save. */
export function resolveOpenAction(
  saved: ArtifactOccurrence | undefined,
  seenIdentity: SeenIdentity | undefined,
  artifact: ParsedArtifact,
  ownerStatus: ThreadMessage["status"] | undefined,
  conflict: boolean,
  reason: UnsavedReason | undefined,
): OpenAction {
  const matched = saved && seenMatchesArtifact(seenIdentity, artifact) ? saved : undefined;
  if (matched && seenMatchesArtifact(seenIdentity, artifact, { verifyFence: true })) {
    return { kind: "prism", prismId: matched.prismId, version: matched.version };
  }
  const held = !matched && (conflict || reason !== undefined);
  if (artifact.streaming || artifact.incomplete || ownerStatus !== "done" || held) {
    return { kind: "draft", unsaved: ownerStatus !== "streaming" };
  }
  return { kind: "persist" };
}

interface ConflictEntry {
  latestVersion: number | null;
  keepIncomplete?: boolean | undefined;
}

/** The artifacts of an answer that finished, in order, ready to save. */
export function completedArtifacts(
  messageId: string,
  content: string,
  options: ArtifactLifecycleOptions = {},
): Pending[] {
  const fences = Boolean(options.fences);
  const items = splitArtifacts(content, { fences }).flatMap((p) =>
    p.type === "artifact" &&
    !p.artifact.streaming &&
    !p.artifact.incomplete &&
    p.artifact.body.trim()
      ? [{ messageId, ordinal: p.ordinal, artifact: p.artifact }]
      : [],
  );
  // Fence fallback only reconciles a single qualifying creation fence.
  if (items.length > 1 && items[0]?.artifact.origin === "fence") return [];
  return items;
}

/** The artifact being written right now in a streaming answer, if any. */
export function streamingArtifact(
  content: string,
  options: ArtifactLifecycleOptions = {},
): ParsedArtifact | null {
  const fences = Boolean(options.fences);
  const parts = splitArtifacts(content, { live: true, fences });
  const artifacts = parts.flatMap((p) => (p.type === "artifact" ? [p.artifact] : []));
  if (artifacts.length > 1 && artifacts[0]?.origin === "fence") return null;
  const last = artifacts.at(-1);
  return last?.streaming ? last : null;
}

/**
 * Chat-side artifact lifecycle: a streaming artifact opens as a draft in the split pane; when
 * the answer finishes (outside Incognito) the server has saved each one, and the pane switches to
 * that version.
 */
export function useChatArtifacts(api: RantaiApi, thread: ChatThread): ChatArtifacts {
  const [regState, setRegState] = useState<RegistryState>(EMPTY_STATE);
  const { registry, identities } = regState;
  const [target, setTarget] = useState<CanvasTarget | null>(null);
  const [reloadKey, setReloadKey] = useState(0);
  const [saving, setSaving] = useState<ReadonlySet<string>>(new Set());
  const [failed, setFailed] = useState<ReadonlySet<string>>(new Set());
  /** How often this chat was asked again since it opened or last saved. */
  const [asked, setAsked] = useState(0);
  /** Saves the server held back because the Prism moved on: the head it reported, if any. */
  const [conflicts, setConflicts] = useState<ReadonlyMap<string, ConflictEntry>>(new Map());
  /** Saves the server refused outright, unless the person insists (a cut-off answer). */
  const [unsaved, setUnsaved] = useState<ReadonlyMap<string, UnsavedReason>>(new Map());
  /** Per chat, because a save can end after the person went on to another one. */
  const registries = useRef(new Map<string, RegistryState>());
  const queue = useRef<Promise<unknown>>(Promise.resolve());
  const live = useRef(new Set<string>());
  const dismissed = useRef(new Set<string>());
  const chatRef = useRef<string | null>(thread.chatId);
  const loadedFor = useRef<string | null | undefined>(undefined);
  const { chatId, incognito, messages, streaming } = thread;

  const keep = useCallback((id: string, next: RegistryState) => {
    registries.current.set(id, next);
    if (chatRef.current === id) setRegState(next);
  }, []);

  /** In the queue, so that no save starts from a list the server is about to correct. */
  const refresh = useCallback(
    (id: string) => {
      queue.current = queue.current.then(async () => {
        // Without the list the cards still work: opening one asks the server for its version.
        const next = await fetchRegistryState(api, id).catch(() => null);
        if (!next) return;
        const prevState = registries.current.get(id) ?? EMPTY_STATE;
        const before = prevState.registry;
        for (const [key, occ] of Object.entries(next.registry.seen)) {
          const prevOcc = before.seen[key];
          const prevId = prevState.identities[key];
          if (
            prevOcc &&
            prevId?.body != null &&
            prevOcc.prismId === occ.prismId &&
            prevOcc.version === occ.version
          ) {
            next.identities[key] = { ...next.identities[key], body: prevId.body };
          }
        }
        keep(id, next);
        const changed = changedChecks(before, next.registry);
        if (chatRef.current !== id || changed.length === 0) return;
        setReloadKey((n) => n + 1);
        setTarget((t) => {
          const moved = changed.find(
            ({ from }) =>
              t?.type === "prism" && t.prismId === from.prismId && t.version === from.version,
          );
          return moved
            ? { type: "prism", prismId: moved.to.prismId, version: moved.to.version }
            : t;
        });
      });
    },
    [api, keep],
  );

  useEffect(() => {
    const prev = chatRef.current;
    chatRef.current = chatId;
    // The first turn of a new chat gains its id mid-stream; only a real switch resets the pane.
    if (prev !== null && prev !== chatId) setTarget(null);
    if (loadedFor.current === chatId) return;
    loadedFor.current = chatId;
    const next =
      chatId && !incognito ? (registries.current.get(chatId) ?? EMPTY_STATE) : EMPTY_STATE;
    setRegState(next);
    setAsked(0);
    if (!chatId) {
      live.current.clear();
      return;
    }
    if (!incognito) refresh(chatId);
  }, [chatId, incognito, refresh]);

  // A check or a repair ends on the server without telling this page, so ask until it has.
  useEffect(() => {
    if (!chatId || incognito) return;
    const seen = Object.values(registry.seen);
    const running = seen.some((o) => o.check === "checking" || o.check === "fixing");
    if (!running && !(seen.some((o) => o.unrepaired) && asked < REPAIR_STARTS_WITHIN)) return;
    const wait = setTimeout(() => {
      refresh(chatId);
      setAsked((n) => n + 1);
    }, CHECK_EVERY_MS);
    return () => clearTimeout(wait);
  }, [chatId, incognito, registry, refresh, asked]);

  const persist = useCallback(
    (items: readonly Pending[], openLast: boolean, choice: SaveChoice = {}) => {
      const id = chatRef.current;
      if (!id || items.length === 0) return;
      setAsked(0);
      const keys = items.map((i) => occurrenceKey(i.messageId, i.ordinal));
      setSaving((s) => new Set([...s, ...keys]));
      queue.current = queue.current.then(async () => {
        let last: { prismId: string; version: number } | null = null;
        for (const item of items) {
          const key = occurrenceKey(item.messageId, item.ordinal);
          try {
            const prev = registries.current.get(id) ?? EMPTY_STATE;
            const r = await saveArtifact(
              api,
              prev.registry,
              id,
              item.messageId,
              item.ordinal,
              item.artifact,
              choice,
            );
            keep(id, {
              registry: r.registry,
              identities: {
                ...prev.identities,
                [key]: {
                  kind: item.artifact.kind,
                  slug: item.artifact.slug,
                  body: item.artifact.body,
                },
              },
            });
            last = r.occurrence;
            setFailed((s) => without(s, key));
            setConflicts((m) => dropKey(m, key));
            setUnsaved((m) => dropKey(m, key));
          } catch (err) {
            if (err instanceof NewerVersionError) {
              setConflicts((m) => {
                const keepInc = Boolean(choice.keepIncomplete || m.get(key)?.keepIncomplete);
                return withKey(m, key, {
                  latestVersion: err.latestVersion,
                  ...(keepInc ? { keepIncomplete: true } : {}),
                });
              });
            } else if (err instanceof NotSavedError) {
              setUnsaved((m) => withKey(m, key, err.reason));
            } else {
              setFailed((s) => new Set(s).add(key));
            }
          }
        }
        setSaving((s) => new Set([...s].filter((k) => !keys.includes(k))));
        if (chatRef.current !== id) return;
        setReloadKey((n) => n + 1);
        if (last && openLast) setTarget({ type: "prism", ...last });
      });
    },
    [api, keep],
  );

  /** With Prisms off the server saves only what was asked for, so nothing more is saved here. */
  const showSaved = useCallback(
    (items: readonly Pending[], openLast: boolean) => {
      const id = chatRef.current;
      if (!id) return;
      setAsked(0);
      refresh(id);
      queue.current = queue.current.then(() => {
        if (chatRef.current !== id) return;
        const state = registries.current.get(id) ?? EMPTY_STATE;
        const last = items
          .flatMap((i) => {
            const key = occurrenceKey(i.messageId, i.ordinal);
            const hit = state.registry.seen[key];
            return hit &&
              seenMatchesArtifact(state.identities[key], i.artifact, { verifyFence: true })
              ? [hit]
              : [];
          })
          .at(-1);
        setReloadKey((n) => n + 1);
        if (last && openLast) setTarget({ type: "prism", ...last });
        else setTarget((t) => (t?.type === "draft" ? null : t));
      });
    },
    [refresh],
  );

  useEffect(() => {
    for (const m of messages) {
      if (m.role !== "assistant") continue;
      const fences = allowsFenceAutoSave(messages, m.id);
      const on = turnPrismsEnabled(messages, m.id, prismsEnabled());
      if (m.status === "streaming") {
        live.current.add(m.id);
        const draft = incognito || !on ? null : streamingArtifact(m.content, { fences });
        if (draft && !dismissed.current.has(m.id)) {
          setTarget((t) =>
            t === null || t.type === "draft" ? { type: "draft", artifact: draft } : t,
          );
        }
        continue;
      }
      if (!live.current.delete(m.id)) continue;
      // An answer that broke off was never cleared by the server; it can be read, not stored.
      if (incognito || !chatId || m.status !== "done" || m.stopped || m.retracted) {
        setTarget((t) => (t?.type === "draft" ? null : t));
        continue;
      }
      // A cut-off answer is saved only when the person asks; its cards say so.
      const done = m.cutOff ? [] : completedArtifacts(m.storedId ?? m.id, m.content, { fences });
      if (done.length === 0) setTarget((t) => (t?.type === "draft" ? null : t));
      else (on ? persist : showSaved)(done, !dismissed.current.has(m.id));
    }
    // The stored chat replaced an answer whose connection was lost: its cards have new ids.
    const replaced = [...live.current].filter((id) => !messages.some((m) => m.id === id));
    if (streaming || replaced.length === 0) return;
    for (const id of replaced) live.current.delete(id);
    setTarget((t) => (t?.type === "draft" ? null : t));
    if (chatId && !incognito) refresh(chatId);
  }, [messages, streaming, incognito, chatId, persist, refresh, showSaved]);

  const ownerOf = (messageId: string) => messages.find((m) => m.id === messageId);
  const keyOf = (messageId: string, ordinal: number) =>
    occurrenceKey(ownerOf(messageId)?.storedId ?? messageId, ordinal);

  /** Why this card holds no saved version, when the server or the answer says. */
  const heldBack = (messageId: string, ordinal: number) => {
    const key = keyOf(messageId, ordinal);
    const owner = ownerOf(messageId);
    const entry = conflicts.get(key);
    const conflict = entry !== undefined || key in registry.conflicts;
    const newer = entry ? entry.latestVersion : (registry.conflicts[key] ?? null);
    const keepIncompleteAccepted = Boolean(entry?.keepIncomplete);
    const reason: UnsavedReason | undefined = owner?.draftOrdinals?.includes(ordinal)
      ? "draft"
      : (unsaved.get(key) ?? (owner?.cutOff ? "cut-off" : undefined));
    return { key, conflict, newer, keepIncompleteAccepted, reason };
  };

  const stateFor = (messageId: string, ordinal: number, artifact: ParsedArtifact) => {
    const { key, conflict, newer, reason } = heldBack(messageId, ordinal);
    const rawSeen = registry.seen[key];
    const seen = rawSeen && seenMatchesArtifact(identities[key], artifact) ? rawSeen : undefined;
    const active =
      target?.type === "prism"
        ? seen !== undefined && target.prismId === seen.prismId && target.version === seen.version
        : target?.type === "draft" && artifact.streaming && target.artifact.slug === artifact.slug;
    const held = !seen && (conflict || reason !== undefined);
    if (!seen && !active && !saving.has(key) && !failed.has(key) && !held) return IDLE_CARD;
    return {
      version: seen?.version ?? null,
      // Broken is only said once no repair is coming.
      check: seen?.unrepaired && asked < REPAIR_STARTS_WITHIN ? "checking" : seen?.check,
      saving: saving.has(key),
      failed: failed.has(key),
      conflict: !seen && conflict,
      ...(newer !== null && !seen && conflict ? { newerVersion: newer } : {}),
      ...(!seen && reason ? { unsaved: reason } : {}),
      active: Boolean(active),
    };
  };

  const open = (messageId: string, ordinal: number, artifact: ParsedArtifact) => {
    const { key, conflict, reason } = heldBack(messageId, ordinal);
    const owner = ownerOf(messageId);
    const action = resolveOpenAction(
      registry.seen[key],
      identities[key],
      artifact,
      owner?.status,
      conflict,
      reason,
    );
    if (action.kind === "prism") {
      setTarget({ type: "prism", prismId: action.prismId, version: action.version });
      return;
    }
    if (action.kind === "draft") {
      dismissed.current.delete(messageId);
      setTarget({ type: "draft", artifact, ...(action.unsaved ? { unsaved: true } : {}) });
      return;
    }
    if (incognito || !chatRef.current || !owner) return;
    persist([{ messageId: owner.storedId ?? messageId, ordinal, artifact }], true);
  };

  const pending = (messageId: string, ordinal: number, artifact: ParsedArtifact) => [
    { messageId: ownerOf(messageId)?.storedId ?? messageId, ordinal, artifact },
  ];
  const replaceNewer = (messageId: string, ordinal: number, artifact: ParsedArtifact) => {
    const { newer, keepIncompleteAccepted } = heldBack(messageId, ordinal);
    // Without the head the server named, nothing can be replaced deliberately: ask it again.
    persist(
      pending(messageId, ordinal, artifact),
      true,
      replaceSaveChoice(newer, keepIncompleteAccepted),
    );
  };
  const keepIncomplete = (messageId: string, ordinal: number, artifact: ParsedArtifact) =>
    persist(pending(messageId, ordinal, artifact), true, { keepIncomplete: true });

  const close = () => {
    const last = messages[messages.length - 1];
    if (last?.status === "streaming") dismissed.current.add(last.id);
    setTarget(null);
  };

  return {
    target,
    reloadKey,
    stateFor,
    open,
    replaceNewer,
    keepIncomplete,
    openPrism: (prismId, version) => setTarget({ type: "prism", prismId, version }),
    selectVersion: (prismId, version) =>
      setTarget((t) => (t?.type === "prism" && t.prismId === prismId ? { ...t, version } : t)),
    close,
  };
}
