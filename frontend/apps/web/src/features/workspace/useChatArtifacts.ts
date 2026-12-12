import { useCallback, useEffect, useRef, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import type { CanvasTarget } from "../prisms/PrismCanvasPane";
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

/** The tag artifacts of an answer that finished, in order, ready to save. */
export function completedArtifacts(messageId: string, content: string): Pending[] {
  return splitArtifacts(content, { fences: false }).flatMap((p) =>
    p.type === "artifact" && !p.artifact.streaming && p.artifact.body.trim()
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
  const regRef = useRef(registry);
  const queue = useRef<Promise<unknown>>(Promise.resolve());
  const live = useRef(new Set<string>());
  const handled = useRef(new Set<string>());
  const dismissed = useRef(new Set<string>());
  const chatRef = useRef<string | null>(thread.chatId);
  const loadedFor = useRef<string | null | undefined>(undefined);
  const { chatId, incognito, messages } = thread;

  useEffect(() => {
    const prev = chatRef.current;
    chatRef.current = chatId;
    // The first turn of a new chat gains its id mid-stream; only a real switch resets the pane.
    if (prev !== null && prev !== chatId) setTarget(null);
    if (loadedFor.current === chatId) return;
    loadedFor.current = chatId;
    const next = chatId && !incognito ? loadRegistry(chatId) : EMPTY_REGISTRY;
    regRef.current = next;
    setRegistry(next);
    if (!chatId) {
      live.current.clear();
      handled.current.clear();
      return;
    }
    if (!incognito) {
      let active = true;
      void hydrateRegistryFromServer(api, chatId, next).then((merged) => {
        if (!active || chatRef.current !== chatId) return;
        regRef.current = merged;
        saveRegistry(chatId, merged);
        setRegistry(merged);
      });
      return () => {
        active = false;
      };
    }
  }, [api, chatId, incognito]);

  const persist = useCallback(
    (items: readonly Pending[], openLast: boolean) => {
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
              regRef.current,
              item.messageId,
              item.ordinal,
              item.artifact,
              id,
            );
            regRef.current = r.registry;
            last = r.occurrence;
            setFailed((s) => (s.has(key) ? new Set([...s].filter((k) => k !== key)) : s));
          } catch {
            setFailed((s) => new Set(s).add(key));
          }
        }
        if (chatRef.current !== id) return;
        saveRegistry(id, regRef.current);
        setRegistry(regRef.current);
        setSaving((s) => new Set([...s].filter((k) => !keys.includes(k))));
        setReloadKey((n) => n + 1);
        if (last && openLast) setTarget({ type: "prism", ...last });
      });
    },
    [api],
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
      if (incognito || !chatId || m.status !== "done") {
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
    if (!seen && !active && !saving.has(key) && !failed.has(key)) return IDLE_CARD;
    return {
      version: seen?.version ?? null,
      saving: saving.has(key),
      failed: failed.has(key),
      active: Boolean(active),
    };
  };

  const open = (messageId: string, ordinal: number, artifact: ParsedArtifact) => {
    const seen = validSeenOccurrence(regRef.current, messageId, ordinal, artifact);
    if (seen) {
      setTarget({ type: "prism", prismId: seen.prismId, version: seen.version });
      return;
    }
    // Until the server has cleared the answer, its text is shown but never stored.
    const owner = messages.find((m) => m.id === messageId);
    if (artifact.streaming || owner?.status !== "done") {
      dismissed.current.delete(messageId);
      const unsaved = owner?.status !== "streaming";
      setTarget({ type: "draft", artifact, ...(unsaved ? { unsaved } : {}) });
      return;
    }
    if (incognito || !chatRef.current) return;
    persist([{ messageId, ordinal, artifact }], true);
  };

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
    openPrism: (prismId, version) => setTarget({ type: "prism", prismId, version }),
    selectVersion: (prismId, version) =>
      setTarget((t) => (t?.type === "prism" && t.prismId === prismId ? { ...t, version } : t)),
    close,
    slugFor: (prismId) => slugForPrism(registry, prismId),
  };
}
