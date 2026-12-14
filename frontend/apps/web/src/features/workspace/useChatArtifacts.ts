import { useCallback, useEffect, useRef, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import type { CanvasTarget } from "../prisms/PrismCanvasPane";
import { PrismConflictError } from "../prisms/prismModel";
import { type ArtifactCardState, IDLE_CARD } from "./ArtifactCard";
import {
  type ArtifactRegistry,
  EMPTY_REGISTRY,
  hydrateRegistryFromServer,
  loadRegistry,
  occurrenceKey,
  persistArtifact,
  saveRegistry,
  slugForPrism,
  validSeenOccurrence,
} from "./artifactSync";
import { type ParsedArtifact, splitArtifacts } from "./artifacts";
import type { ChatThread } from "./chatThread";

export interface ChatArtifacts {
  target: CanvasTarget | null;
  /** Bumped after each save so an open canvas refetches its versions. */
  reloadKey: number;
  stateFor: (messageId: string, ordinal: number, artifact: ParsedArtifact) => ArtifactCardState;
  open: (messageId: string, ordinal: number, artifact: ParsedArtifact) => void;
  /** Saves an answer on top of versions made elsewhere since, as the person asked. */
  replaceNewer: (messageId: string, ordinal: number, artifact: ParsedArtifact) => void;
  openPrism: (prismId: string, version: number | null) => void;
  selectVersion: (prismId: string, version: number) => void;
  close: () => void;
  slugFor: (prismId: string) => string | null;
}

interface Pending {
  messageId: string;
  ordinal: number;
  artifact: ParsedArtifact;
}

function without(set: ReadonlySet<string>, key: string): ReadonlySet<string> {
  return set.has(key) ? new Set([...set].filter((k) => k !== key)) : set;
}

/** The tag artifacts of an answer that finished, in order, ready to save. */
export function completedArtifacts(messageId: string, content: string): Pending[] {
  return splitArtifacts(content, { fences: false }).flatMap((p) =>
    p.type === "artifact" &&
    !p.artifact.streaming &&
    !p.artifact.incomplete &&
    p.artifact.body.trim()
      ? [{ messageId, ordinal: p.ordinal, artifact: p.artifact }]
      : [],
  );
}

/** The artifact being written right now in a streaming answer, if any. */
export function streamingArtifact(content: string): ParsedArtifact | null {
  const parts = splitArtifacts(content, { live: true, fences: false });
  for (let i = parts.length - 1; i >= 0; i--) {
    const p = parts[i];
    if (p?.type === "artifact") return p.artifact.streaming ? p.artifact : null;
  }
  return null;
}

/**
 * Chat-side artifact lifecycle: a streaming artifact opens as a draft in the split pane; when
 * the answer finishes (outside Incognito) each artifact is saved — a new slug creates a Prism,
 * a repeated slug versions it — and the pane switches to the saved version.
 */
export function useChatArtifacts(api: RantaiApi, thread: ChatThread): ChatArtifacts {
  const [registry, setRegistry] = useState<ArtifactRegistry>(EMPTY_REGISTRY);
  const [target, setTarget] = useState<CanvasTarget | null>(null);
  const [reloadKey, setReloadKey] = useState(0);
  const [saving, setSaving] = useState<ReadonlySet<string>>(new Set());
  const [failed, setFailed] = useState<ReadonlySet<string>>(new Set());
  const [conflicts, setConflicts] = useState<ReadonlySet<string>>(new Set());
  /** Per chat, because a save can end after the person went on to another one. */
  const registries = useRef(new Map<string, ArtifactRegistry>());
  const queue = useRef<Promise<unknown>>(Promise.resolve());
  const live = useRef(new Set<string>());
  const handled = useRef(new Set<string>());
  const dismissed = useRef(new Set<string>());
  const chatRef = useRef<string | null>(thread.chatId);
  const loadedFor = useRef<string | null | undefined>(undefined);
  const { chatId, incognito, messages } = thread;

  const keep = useCallback((id: string, next: ArtifactRegistry) => {
    registries.current.set(id, next);
    saveRegistry(id, next);
    if (chatRef.current === id) setRegistry(next);
  }, []);

  useEffect(() => {
    const prev = chatRef.current;
    chatRef.current = chatId;
    // The first turn of a new chat gains its id mid-stream; only a real switch resets the pane.
    if (prev !== null && prev !== chatId) setTarget(null);
    if (loadedFor.current === chatId) return;
    loadedFor.current = chatId;
    const next =
      chatId && !incognito
        ? (registries.current.get(chatId) ?? loadRegistry(chatId))
        : EMPTY_REGISTRY;
    if (chatId) registries.current.set(chatId, next);
    setRegistry(next);
    if (!chatId) {
      live.current.clear();
      handled.current.clear();
      return;
    }
    if (!incognito) {
      // In the queue, so that no save starts from a list the server is about to correct.
      queue.current = queue.current.then(async () => {
        const known = registries.current.get(chatId) ?? EMPTY_REGISTRY;
        keep(chatId, await hydrateRegistryFromServer(api, chatId, known));
      });
    }
  }, [api, chatId, incognito, keep]);

  const persist = useCallback(
    (items: readonly Pending[], openLast: boolean, replaceNewer = false) => {
      const id = chatRef.current;
      if (!id || items.length === 0) return;
      const keys = items.map((i) => occurrenceKey(i.messageId, i.ordinal));
      setSaving((s) => new Set([...s, ...keys]));
      queue.current = queue.current.then(async () => {
        let last: { prismId: string; version: number } | null = null;
        for (const item of items) {
          const key = occurrenceKey(item.messageId, item.ordinal);
          try {
            const r = await persistArtifact(
              api,
              registries.current.get(id) ?? EMPTY_REGISTRY,
              item.messageId,
              item.ordinal,
              item.artifact,
              id,
              replaceNewer,
            );
            keep(id, r.registry);
            last = r.occurrence;
            setFailed((s) => without(s, key));
            setConflicts((s) => without(s, key));
          } catch (err) {
            const mark = err instanceof PrismConflictError ? setConflicts : setFailed;
            mark((s) => new Set(s).add(key));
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

  useEffect(() => {
    for (const m of messages) {
      if (m.role !== "assistant") continue;
      if (m.status === "streaming") {
        live.current.add(m.id);
        const draft = incognito ? null : streamingArtifact(m.content);
        if (draft && !dismissed.current.has(m.id)) {
          setTarget((t) =>
            t === null || t.type === "draft" ? { type: "draft", artifact: draft } : t,
          );
        }
        continue;
      }
      if (!live.current.has(m.id) || handled.current.has(m.id)) continue;
      handled.current.add(m.id);
      // An answer that broke off was never cleared by the server; it can be read, not stored.
      if (incognito || !chatId || m.status !== "done" || m.stopped || m.retracted) {
        setTarget((t) => (t?.type === "draft" ? null : t));
        continue;
      }
      const done = completedArtifacts(m.id, m.content);
      if (done.length === 0) setTarget((t) => (t?.type === "draft" ? null : t));
      else persist(done, !dismissed.current.has(m.id));
    }
  }, [messages, incognito, chatId, persist]);

  const stateFor = (messageId: string, ordinal: number, artifact: ParsedArtifact) => {
    const key = occurrenceKey(messageId, ordinal);
    const seen = validSeenOccurrence(registry, messageId, ordinal, artifact);
    const active =
      target?.type === "prism"
        ? seen !== undefined && target.prismId === seen.prismId && target.version === seen.version
        : target?.type === "draft" && artifact.streaming && target.artifact.slug === artifact.slug;
    if (!seen && !active && !saving.has(key) && !failed.has(key) && !conflicts.has(key))
      return IDLE_CARD;
    return {
      version: seen?.version ?? null,
      saving: saving.has(key),
      failed: failed.has(key),
      conflict: conflicts.has(key),
      active: Boolean(active),
    };
  };

  const open = (messageId: string, ordinal: number, artifact: ParsedArtifact) => {
    const seen = validSeenOccurrence(registry, messageId, ordinal, artifact);
    if (seen) {
      setTarget({ type: "prism", prismId: seen.prismId, version: seen.version });
      return;
    }
    // Until the server has cleared the answer, its text is shown but never stored.
    const owner = messages.find((m) => m.id === messageId);
    const key = occurrenceKey(messageId, ordinal);
    if (
      artifact.streaming ||
      artifact.incomplete ||
      owner?.status !== "done" ||
      conflicts.has(key)
    ) {
      dismissed.current.delete(messageId);
      const unsaved = owner?.status !== "streaming";
      setTarget({ type: "draft", artifact, ...(unsaved ? { unsaved } : {}) });
      return;
    }
    if (incognito || !chatRef.current) return;
    persist([{ messageId, ordinal, artifact }], true);
  };

  const replaceNewer = (messageId: string, ordinal: number, artifact: ParsedArtifact) =>
    persist([{ messageId, ordinal, artifact }], true, true);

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
    openPrism: (prismId, version) => setTarget({ type: "prism", prismId, version }),
    selectVersion: (prismId, version) =>
      setTarget((t) => (t?.type === "prism" && t.prismId === prismId ? { ...t, version } : t)),
    close,
    slugFor: (prismId) => slugForPrism(registry, prismId),
  };
}
