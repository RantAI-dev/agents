import type { MotionProposalDto, PrismDetailDto, RantaiApi } from "@rantai/api-client";
import { createContext } from "react";
import type { FixRequest } from "./prismRuntime";

export type SendProposal = (
  body: Parameters<RantaiApi["createMotionProposal"]>[1],
  key: string,
) => Promise<void>;

export interface ChatPreview {
  prismId: string;
  proposal: MotionProposalDto;
  refresh: () => void;
}

export interface PrismChat {
  api: RantaiApi;
  edit: (detail: PrismDetailDto, version: number, restore: boolean) => void;
  fix: (detail: PrismDetailDto, request: FixRequest) => void;
  propose: (detail: PrismDetailDto, ...args: Parameters<SendProposal>) => Promise<void>;
  open: (prismId: string, version: number | null) => void;
  compare: (preview: ChatPreview) => void;
  preview: ChatPreview | null;
  consumed: () => void;
}

// Only the signed-in workspace supplies this. Public reviews have no private chat.
export const PrismChatContext = createContext<PrismChat | null>(null);

export function canvasChat(
  chat: PrismChat | null,
  detail: PrismDetailDto,
  suppliedFix: ((request: FixRequest) => void) | undefined,
  close: () => void,
) {
  if (!chat) return { onFix: suppliedFix, sendToChat: undefined };
  const onFix = (request: FixRequest) => {
    close();
    chat.fix(detail, request);
  };
  const sendToChat: SendProposal = async (body, key) => {
    await chat.propose(detail, body, key);
    close();
  };
  return { onFix: suppliedFix ?? onFix, sendToChat };
}
