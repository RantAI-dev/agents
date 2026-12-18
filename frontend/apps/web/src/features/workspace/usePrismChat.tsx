import type { ChatSessionDto, PrismDetailDto, PrismRef, RantaiApi } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { type Dispatch, useCallback, useEffect, useRef, useState } from "react";
import type { ChatPreview, PrismChat } from "../prisms/prismChat";
import { asPrismKind } from "../prisms/prismModel";
import { type FixRequest, fixContext, fixPrompt } from "../prisms/prismRuntime";
import type { SendExtras } from "./Composer";
import type { ChatThread, ThreadAction } from "./chatThread";
import type { ChatArtifacts } from "./useChatArtifacts";
import { scrollParent } from "./useStickToBottom";

interface Options {
  api: RantaiApi;
  thread: ChatThread;
  dispatch: Dispatch<ThreadAction>;
  artifacts: ChatArtifacts;
  inChat: boolean;
  routeChatId: string | null;
  location: string;
  navigate: (id: string | null) => void;
  created: (session: ChatSessionDto) => void;
  send: (text: string, extras: SendExtras & { prismRefs?: PrismRef[] }) => void;
}

interface Destination {
  chatId: string | null;
  prismId: string;
  version: number;
  edit?: FixRequest;
  fix?: FixRequest;
}

const phone = () => window.matchMedia("(max-width: 960px)").matches;

export function usePrismChat(o: Options) {
  const { api, thread, artifacts, inChat, routeChatId, location } = o;
  const [pending, setPending] = useState<Destination | null>(null);
  const [edit, setEdit] = useState<FixRequest | null>(null);
  const [preview, setPreview] = useState<ChatPreview | null>(null);
  const pendingRef = useRef<Destination | null>(null);
  const active = useRef(location);
  active.current = location;
  const newChat = useRef<{ id: string; session: Promise<ChatSessionDto> } | null>(null);
  const target = artifacts.target;
  const chatFor = (detail: PrismDetailDto) =>
    inChat || (target?.type === "prism" && target.prismId === detail.prism.id && thread.chatId)
      ? thread.chatId
      : (detail.chatId ?? null);

  const enter = (dest: Destination) => {
    if (!inChat || thread.chatId !== dest.chatId) o.navigate(dest.chatId);
    pendingRef.current = dest;
    setPending(dest);
  };
  const clear = useCallback(() => {
    pendingRef.current = null;
    setPending(null);
  }, []);

  // A restored chat must have its own agent, project and history before we start a turn.
  useEffect(() => {
    if (!inChat || !pending || pending !== pendingRef.current) return;
    if (pending.chatId !== routeChatId) {
      clear();
      return;
    }
    if (pending.chatId !== thread.chatId || (pending.fix && thread.streaming)) return;
    clear();
    if (phone()) artifacts.close();
    else artifacts.openPrism(pending.prismId, pending.version);
    setEdit(pending.edit ?? null);
    if (pending.fix) o.send(fixPrompt(pending.fix), fixContext(pending.fix));
    requestAnimationFrame(() => {
      const scroller = scrollParent(document.querySelector(".thread__end"));
      if (scroller) scroller.scrollTop = scroller.scrollHeight;
      if (pending.edit) document.querySelector<HTMLTextAreaElement>(".composer__input")?.focus();
    });
  });

  useEffect(() => {
    if (!inChat) {
      setEdit(null);
      setPreview(null);
      clear();
    }
  }, [inChat, clear]);
  useEffect(() => {
    if (thread.chatId !== routeChatId) {
      setEdit(null);
      setPreview(null);
    }
  }, [routeChatId, thread.chatId]);

  useEffect(() => {
    if (
      edit &&
      target &&
      (target.type !== "prism" ||
        target.prismId !== edit.prismId ||
        target.version !== edit.version)
    )
      setEdit(null);
  }, [edit, target]);

  const chat: PrismChat = {
    api,
    edit: (detail, version, restore) => {
      const { id: prismId, title, kind, ownedByMe } = detail.prism;
      enter({
        chatId: chatFor(detail),
        prismId,
        version,
        edit: {
          prismId,
          title,
          kind: asPrismKind(kind),
          version,
          owned: Boolean(ownedByMe),
          restore,
          error: "",
        },
      });
    },
    fix: (detail, fix) =>
      enter({ chatId: chatFor(detail), prismId: fix.prismId, version: fix.version, fix }),
    propose: async (detail, body, key) => {
      const { id: prismId, title } = detail.prism;
      let chatId = chatFor(detail);
      if (!chatId) {
        // An uncertain POST must retry against the same destination with the same key.
        if (newChat.current?.id !== prismId) {
          const session = api.createChat({ title });
          newChat.current = { id: prismId, session };
          session.then(o.created, () => {
            if (newChat.current?.session === session) newChat.current = null;
          });
        }
        chatId = (await newChat.current.session).id;
      }
      const created = await api.createMotionProposal(prismId, { ...body, chatId }, key);
      newChat.current = null;
      if (active.current !== location) return;
      const count = body.threads.length;
      const version = body.expectedBaseVersion;
      if (chatId === thread.chatId) {
        o.dispatch({
          type: "motion-preview",
          chatId,
          prismId,
          id: created.id,
          content: `Preview edits from ${count} selected ${count === 1 ? "note" : "notes"} on v${version}.`,
        });
      }
      enter({ chatId, prismId, version });
    },
    preview,
    open: artifacts.openPrism,
    compare: (next) => {
      artifacts.openPrism(next.prismId, next.proposal.baseVersion);
      setPreview(next);
    },
    consumed: () => setPreview(null),
  };
  const waiting = pending?.fix && thread.streaming;
  const cancel = () => {
    clear();
    setEdit(null);
    setPreview(null);
  };
  const notice =
    edit || waiting ? (
      <div className="prism-chat-target">
        <span>
          {waiting
            ? "Edit queued until this answer finishes"
            : `${edit?.owned ? "Editing" : "Using"} v${edit?.version} · ${edit?.title}`}
        </span>
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          aria-label="Cancel edit"
          icon={<Icon name="x" size={14} />}
          onClick={cancel}
        />
      </div>
    ) : null;
  const send = (text: string, extras: SendExtras) => {
    if (!edit) return o.send(text, extras);
    setEdit(null);
    o.send(text, { ...extras, ...fixContext(edit), prismIds: extras.prismIds });
  };
  return { chat, notice, send, cancel };
}
