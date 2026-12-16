import type { RantaiApi } from "../../lib/api";
import { MotionStoryboardCard } from "../prisms/motion/storyboard/MotionStoryboardCard";
import { chatFiles } from "../prisms/motion/storyboard/storyboardModel";
import type { ArtifactHandlers } from "./ChatThreadView";
import type { ChatThread } from "./chatThread";
import type { ChatArtifacts } from "./useChatArtifacts";

/**
 * What the artifact cards of a chat do. Incognito saves nothing, so its cards only show source and
 * a storyboard there stays plain; elsewhere a storyboard is the server's saved, editable copy.
 */
export function chatArtifactHandlers(
  api: RantaiApi,
  thread: ChatThread,
  artifacts: ChatArtifacts,
): ArtifactHandlers {
  const saved = !thread.incognito;
  const chatId = thread.chatId;
  const files = chatFiles(thread.messages.map((m) => m.attachments));
  return {
    stateFor: artifacts.stateFor,
    onOpen: saved ? artifacts.open : undefined,
    onReplaceNewer: saved ? artifacts.replaceNewer : undefined,
    onKeepIncomplete: saved ? artifacts.keepIncomplete : undefined,
    onCloseCanvas: artifacts.close,
    storyboard:
      saved && chatId
        ? (message, ordinal) => {
            const messageId = message.storedId ?? message.id;
            return (
              <MotionStoryboardCard
                key={`${messageId}:${ordinal}`}
                api={api}
                chatId={chatId}
                messageId={messageId}
                ordinal={ordinal}
                files={files}
                onOpenPrism={artifacts.openPrism}
              />
            );
          }
        : undefined,
  };
}
