import { Icon, cx } from "@rantai/ui";
import type { ChatThread } from "./chatThread";

/** The live message list; incognito threads keep the muted, dashed treatment of the composer. */
export function ChatThreadView({ thread }: { thread: ChatThread }) {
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
              {m.content}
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
    </section>
  );
}
