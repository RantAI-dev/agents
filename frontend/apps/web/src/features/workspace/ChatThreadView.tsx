import { Icon, cx } from "@rantai/ui";
import { useState } from "react";
import { CitationViewer } from "../knowledge/CitationViewer";
import { CitedText, SourcesCard } from "../knowledge/CitedAnswer";
import type { ChatThread, ThreadMessage } from "./chatThread";

interface OpenSource {
  messageId: string;
  index: number;
}

function MessageBody({
  message,
  activeSource,
  onOpenSource,
}: {
  message: ThreadMessage;
  activeSource: number | null;
  onOpenSource: (index: number) => void;
}) {
  const citations = message.role === "assistant" ? (message.citations ?? []) : [];
  if (citations.length === 0) return <>{message.content}</>;
  return (
    <>
      <span className="msg__text">
        <CitedText
          text={message.content}
          citations={citations}
          activeSource={activeSource}
          onOpenSource={onOpenSource}
        />
      </span>
      <SourcesCard
        text={message.content}
        citations={citations}
        activeSource={activeSource}
        onOpenSource={onOpenSource}
      />
    </>
  );
}

/** The live message list; incognito threads keep the muted, dashed treatment of the composer. */
export function ChatThreadView({ thread }: { thread: ChatThread }) {
  const [open, setOpen] = useState<OpenSource | null>(null);
  const viewing = open ? thread.messages.find((m) => m.id === open.messageId) : undefined;
  const viewerCitations = viewing?.citations ?? [];

  return (
    <section
      className={cx("thread", thread.incognito && "thread--incognito")}
      aria-label={thread.incognito ? "Incognito conversation" : "Conversation"}
      aria-busy={thread.streaming}
    >
      {thread.incognito ? (
        <span className="incog-banner thread__banner">
          <Icon name="ghost" size={14} />
          Incognito · not saved to history or memory
        </span>
      ) : null}
      <ol className="thread__list">
        {thread.messages.map((m) => (
          <li
            key={m.id}
            className={cx("msg", `msg--${m.role}`, m.status === "failed" && "msg--failed")}
          >
            {m.role === "assistant" ? (
              <span className="msg__avatar" aria-hidden="true">
                <Icon name="sparkle" size={13} />
              </span>
            ) : null}
            <div className="msg__body">
              <MessageBody
                message={m}
                activeSource={open?.messageId === m.id ? open.index : null}
                onOpenSource={(index) => setOpen({ messageId: m.id, index })}
              />
              {m.role === "assistant" && m.status === "streaming" ? (
                <span className="msg__caret" aria-label="RantAI is responding" />
              ) : null}
            </div>
          </li>
        ))}
      </ol>
      {thread.error ? (
        <p className="thread__error" role="alert">
          {thread.error}
        </p>
      ) : null}
      {open && viewerCitations.length > 0 ? (
        <CitationViewer
          citations={viewerCitations}
          activeIndex={open.index}
          onSelect={(index) => setOpen({ messageId: open.messageId, index })}
          onClose={() => setOpen(null)}
        />
      ) : null}
    </section>
  );
}
