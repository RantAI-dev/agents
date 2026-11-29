import { Icon, PixelAgentTile, cx } from "@rantai/ui";
import { type ReactNode, useState } from "react";
import { CitationViewer, type DocumentLoader } from "../knowledge/CitationViewer";
import { CitedMarkdown, SourcesCard } from "../knowledge/CitedAnswer";
import { MarkdownBody } from "./MarkdownBody";
import { MessageActions } from "./MessageActions";
import type { ChatThread, ThreadMessage } from "./chatThread";

interface OpenSource {
  messageId: string;
  index: number;
}

export interface ChatThreadViewProps {
  thread: ChatThread;
  /** Loads full documents into the source viewer; without it only the cited passage shows. */
  api?: DocumentLoader | undefined;
  /** Re-sends a user prompt; enables Retry on the latest answer. */
  onRetry?: ((prompt: string) => void) | undefined;
  chatTitle?: string | null | undefined;
  /** Read-only project badge shown at the top of the thread when the chat belongs to a project. */
  projectName?: string | null | undefined;
  /** Shown as "Answered by …" on assistant turns. */
  agentName?: string | null | undefined;
  /** The docked composer, kept in the conversation pane so the source viewer sits beside both. */
  footer?: ReactNode;
}

function AssistantBody({
  message,
  activeSource,
  onOpenSource,
}: {
  message: ThreadMessage;
  activeSource: number | null;
  onOpenSource: (index: number) => void;
}) {
  const citations = message.citations ?? [];
  if (citations.length === 0) return <MarkdownBody source={message.content} />;
  return (
    <>
      <CitedMarkdown
        source={message.content}
        citations={citations}
        activeSource={activeSource}
        onOpenSource={onOpenSource}
      />
      <SourcesCard
        text={message.content}
        citations={citations}
        activeSource={activeSource}
        onOpenSource={onOpenSource}
      />
    </>
  );
}

/** The prompt that produced the answer at `index`: the nearest user turn before it. */
export function promptBefore(messages: readonly ThreadMessage[], index: number): string | null {
  for (let i = index - 1; i >= 0; i--) {
    const m = messages[i];
    if (m?.role === "user") return m.content;
  }
  return null;
}

function lastAssistantIndex(messages: readonly ThreadMessage[]): number {
  for (let i = messages.length - 1; i >= 0; i--) if (messages[i]?.role === "assistant") return i;
  return -1;
}

/** The live message list; incognito threads keep the muted, dashed treatment of the composer. */
export function ChatThreadView({
  thread,
  api,
  onRetry,
  chatTitle,
  projectName,
  agentName,
  footer,
}: ChatThreadViewProps) {
  const [open, setOpen] = useState<OpenSource | null>(null);
  const viewing = open ? thread.messages.find((m) => m.id === open.messageId) : undefined;
  const viewerCitations = viewing?.citations ?? [];
  const lastAssistant = lastAssistantIndex(thread.messages);
  const viewerOpen = open !== null && viewerCitations.length > 0;

  return (
    <div className={cx("thread-split", viewerOpen && "thread-split--viewer")}>
      <div className="thread-split__main convo">
        <section
          className={cx("thread", thread.incognito && "thread--incognito")}
          aria-label={thread.incognito ? "Incognito conversation" : "Conversation"}
          aria-busy={thread.streaming}
        >
          {chatTitle ? <h2 className="sr-only">{chatTitle}</h2> : null}
          {projectName && !thread.incognito ? (
            <span className="thread__project-pill" aria-label={`Project: ${projectName}`}>
              <Icon name="folder" size={12} />
              <span>{projectName}</span>
            </span>
          ) : null}
          {thread.incognito ? (
            <span className="incog-banner thread__banner">
              <Icon name="ghost" size={14} />
              Incognito · not saved to history or memory
            </span>
          ) : null}
          <ol className="thread__list">
            {thread.messages.map((m, i) => {
              const settled = m.status === "done" || m.status === "failed";
              const prompt =
                onRetry && i === lastAssistant ? promptBefore(thread.messages, i) : null;
              return (
                <li
                  key={m.id}
                  className={cx("msg", `msg--${m.role}`, m.status === "failed" && "msg--failed")}
                >
                  {m.role === "assistant" ? (
                    <div className="msg__body">
                      <span className="msg__by">
                        <PixelAgentTile size="sm" />
                        <span>
                          Answered by <b>{agentName || "RantAI"}</b>
                        </span>
                      </span>
                      <AssistantBody
                        message={m}
                        activeSource={open?.messageId === m.id ? open.index : null}
                        onOpenSource={(index) => setOpen({ messageId: m.id, index })}
                      />
                      {m.status === "streaming" ? (
                        <span className="msg__caret" aria-label="RantAI is responding" />
                      ) : null}
                      {settled && (m.content || prompt) ? (
                        <MessageActions
                          markdown={m.content}
                          onRetry={
                            prompt && !thread.streaming ? () => onRetry?.(prompt) : undefined
                          }
                        />
                      ) : null}
                    </div>
                  ) : (
                    <div className="msg__body">{m.content}</div>
                  )}
                </li>
              );
            })}
          </ol>
          {thread.error ? (
            <p className="thread__error" role="alert">
              {thread.error}
            </p>
          ) : null}
        </section>
        {footer}
      </div>
      {viewerOpen ? (
        <CitationViewer
          citations={viewerCitations}
          activeIndex={open.index}
          onSelect={(index) => setOpen({ messageId: open.messageId, index })}
          onClose={() => setOpen(null)}
          api={api}
        />
      ) : null}
    </div>
  );
}
