// Server calls behind the Agents screens, kept out of the components so tests can drive them
// against a scripted fetch.

import type {
  AgentDto,
  AgentGrantDto,
  KbDto,
  McpServerDto,
  RantaiApi,
  UpsertAgentGrantRequest,
} from "@rantai/api-client";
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

/** `publish` creates it already published; otherwise it starts life as a draft. */
export function createAgentFromDraft(
  api: RantaiApi,
  draft: AgentDraft,
  publish = false,
): Promise<AgentDto> {
  const body = draftToCreate(draft);
  return api.createAgent(publish ? { ...body, status: "published" } : body);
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
  /** The incognito chat the turn ran in; pass it back so the next turn sees this one. */
  chatId: string;
}

/**
 * One sandbox turn against the saved agent in an incognito chat, so tests never land in the
 * builder's recents. The chat is created on the first turn and reused after, which is what makes
 * the conversation multi-turn. `onText` gets the reply as it grows.
 */
export async function runTestTurn(
  api: RantaiApi,
  agent: AgentDto,
  text: string,
  onText: (reply: string) => void,
  signal?: AbortSignal,
  chatId?: string | null,
): Promise<TestTurnResult> {
  const id =
    chatId ??
    (
      await api.createChat({
        title: `Test: ${agent.name}`,
        isIncognito: true,
        agentId: agent.id,
      })
    ).id;
  let reply = "";
  let echoed = false;
  let failed = false;
  const result = await api.sendChatMessageStream(
    id,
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
  return { reply, failed: failed || result.outcome === "failed", chatId: id };
}

// ---- Access grants ----

export type GrantLevel = "view" | "edit" | "admin";
export const GRANT_LEVELS: ReadonlyArray<{ value: GrantLevel; label: string }> = [
  { value: "view", label: "Can use" },
  { value: "edit", label: "Can edit" },
  { value: "admin", label: "Admin" },
];

export function asGrantLevel(value: string): GrantLevel {
  return value === "edit" || value === "admin" ? value : "view";
}

export interface GrantPrincipal {
  kind: "user" | "org_unit";
  id: string;
  label: string;
}

export interface AccessData {
  grants: AgentGrantDto[];
  /** The caller's tenant, the principal behind "Everyone in workspace"; null if /v1/me failed. */
  tenantId: string | null;
  /** People and teams to grant to; empty for non-admins, who type an ID instead. */
  principals: GrantPrincipal[];
}

export async function loadAccess(api: RantaiApi, agentId: string): Promise<AccessData> {
  const [grants, me, users, units] = await Promise.all([
    api.listAgentGrants(agentId),
    api.getMe().catch(() => null),
    api.listAdminUsers().catch(() => null),
    api.listAdminOrgUnits().catch(() => null),
  ]);
  const principals: GrantPrincipal[] = [
    ...(users?.data ?? []).map((u) => ({
      kind: "user" as const,
      id: u.userId,
      label: u.displayName || u.email,
    })),
    ...(units?.data ?? []).map((o) => ({ kind: "org_unit" as const, id: o.id, label: o.name })),
  ];
  return { grants: grants.data, tenantId: me?.tenantId ?? null, principals };
}

/** Upserts one grant and returns the list with it in place of any earlier row for that principal. */
export async function grantAccess(
  api: RantaiApi,
  agentId: string,
  grants: readonly AgentGrantDto[],
  body: UpsertAgentGrantRequest,
): Promise<AgentGrantDto[]> {
  const saved = await api.upsertAgentGrant(agentId, body);
  return [...grants.filter((g) => g.principalId !== saved.principalId), saved];
}

export async function revokeAccess(
  api: RantaiApi,
  agentId: string,
  grants: readonly AgentGrantDto[],
  principalId: string,
): Promise<AgentGrantDto[]> {
  await api.deleteAgentGrant(agentId, principalId);
  return grants.filter((g) => g.principalId !== principalId);
}
