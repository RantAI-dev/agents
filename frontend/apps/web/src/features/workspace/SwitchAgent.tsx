import type { AgentDto, ChatAttachmentDto } from "@rantai/api-client";
import { Button, Modal, PixelAgentTile } from "@rantai/ui";
import { type ReactNode, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";
import { agentGlyph } from "../agents/aiDraft";
import { userTurnBefore } from "./ChatThreadView";
import type { ChatThread, ThreadMessage } from "./chatThread";

/** Only a switch on the newest answer says the router chose wrongly for that question. */
export function isNewestAnswer(messages: readonly ThreadMessage[], index: number): boolean {
  return (
    messages[index]?.role === "assistant" &&
    !messages.slice(index + 1).some((m) => m.role === "assistant")
  );
}

/**
 * "switch" beside a routed answer: the person picks another agent, the chat is pinned to it (so
 * Auto stops routing this conversation), and the same question is asked again.
 */
export function useAgentSwitch({
  api,
  thread,
  agents,
  onPinned,
  onRetry,
}: {
  api: RantaiApi;
  thread: ChatThread;
  agents: readonly AgentDto[];
  /** Mirrors the pin locally so the composer shows the chosen agent. */
  onPinned: (agent: AgentDto) => void;
  onRetry: (prompt: string, attachments?: readonly ChatAttachmentDto[]) => void;
}): { onSwitchAgent: (messageId: string) => void; dialog: ReactNode } {
  const [messageId, setMessageId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const index = thread.messages.findIndex((m) => m.id === messageId);
  const current = index >= 0 ? thread.messages[index]?.answeredBy?.agentId : undefined;
  const choices = agents.filter((a) => a.id !== current && a.publishedVersionId);

  const close = () => {
    setMessageId(null);
    setError(null);
  };

  const pick = async (agent: AgentDto) => {
    const asked = index >= 0 ? userTurnBefore(thread.messages, index) : null;
    if (!thread.chatId || !asked) return close();
    setBusy(true);
    try {
      await api.pinChatAgent(thread.chatId, agent.id, isNewestAnswer(thread.messages, index));
      onPinned(agent);
      close();
      onRetry(asked.content, asked.attachments);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const dialog = (
    <Modal open={messageId !== null} onClose={close} title="Answer with another agent">
      <p className="switch-lede">
        This chat stays with the agent you pick, and your question is asked again.
      </p>
      {choices.length === 0 ? (
        <p className="switch-empty">No other agents are available to you.</p>
      ) : (
        <ul className="switch-list">
          {choices.map((a) => (
            <li key={a.id}>
              <button
                type="button"
                className="switch-opt"
                disabled={busy}
                onClick={() => void pick(a)}
              >
                <PixelAgentTile glyph={agentGlyph(a)} src={a.avatarUrl} size="sm" />
                <span className="switch-opt__text">
                  <b>{a.name}</b>
                  {a.description ? <span>{a.description}</span> : null}
                </span>
              </button>
            </li>
          ))}
        </ul>
      )}
      {error ? (
        <p className="adm-alert" role="alert">
          {error}
        </p>
      ) : null}
      <div className="switch-foot">
        <Button variant="ghost" onClick={close}>
          Cancel
        </Button>
      </div>
    </Modal>
  );

  return { onSwitchAgent: setMessageId, dialog };
}
