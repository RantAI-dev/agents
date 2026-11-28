// Server calls behind the Agents screens, kept out of the components so tests can drive them
// against a scripted fetch.

import type { AgentDto, KbDto, McpServerDto, RantaiApi } from "@rantai/api-client";
import { type AgentDraft, draftToCreate, draftToUpdate } from "./agentDraft";

/** Follows `nextCursor` a bounded number of pages so a long list never spins forever. */
async function allPages<T>(
  load: (cursor?: string) => Promise<{ data: T[]; nextCursor?: string | null }>,
  maxPages = 10,
): Promise<T[]> {
  const out: T[] = [];
  let cursor: string | undefined;
  for (let i = 0; i < maxPages; i++) {
    const page = await load(cursor);
    out.push(...page.data);
    if (!page.nextCursor) break;
    cursor = page.nextCursor;
  }
  return out;
}

export function loadAgents(api: RantaiApi): Promise<AgentDto[]> {
  return allPages((c) => api.listAgents(c));
}

export interface EditorSources {
  kbs: KbDto[];
  servers: McpServerDto[];
}

/** Knowledge and tools for the editor; one failing list leaves the other usable. */
export async function loadEditorSources(api: RantaiApi): Promise<EditorSources> {
  const [kbs, servers] = await Promise.all([
    allPages((c) => api.listKbs(c)).catch(() => [] as KbDto[]),
    allPages((c) => api.listMcpServers(c)).catch(() => [] as McpServerDto[]),
  ]);
  return { kbs, servers };
}

export function createAgentFromDraft(api: RantaiApi, draft: AgentDraft): Promise<AgentDto> {
  return api.createAgent(draftToCreate(draft));
}

export function saveAgentDraft(
  api: RantaiApi,
  id: string,
  draft: AgentDraft,
  publish: boolean,
): Promise<AgentDto> {
  return api.updateAgent(id, draftToUpdate(draft, publish));
}

export interface TestTurnResult {
  reply: string;
  failed: boolean;
}

/**
 * One sandbox turn against the saved agent in an incognito chat, so tests never land in the
 * builder's recents. `onText` gets the reply as it grows.
 */
export async function runTestTurn(
  api: RantaiApi,
  agent: AgentDto,
  text: string,
  onText: (reply: string) => void,
  signal?: AbortSignal,
): Promise<TestTurnResult> {
  const chat = await api.createChat({
    title: `Test: ${agent.name}`,
    isIncognito: true,
    agentId: agent.id,
  });
  let reply = "";
  let echoed = false;
  let failed = false;
  const result = await api.sendChatMessageStream(
    chat.id,
    { content: text, agentId: agent.id },
    (event) => {
      if (event.type === "delta") {
        // The run's first delta is the server's persisted copy of the user turn.
        if (!echoed) {
          echoed = true;
          return;
        }
        reply += event.text;
        onText(reply);
      }
      if (event.type === "failed") failed = true;
    },
    signal,
  );
  return { reply, failed: failed || result.outcome === "failed" };
}
