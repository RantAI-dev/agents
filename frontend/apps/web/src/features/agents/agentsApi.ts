// Server calls behind the Agents screens, kept out of the components so tests can drive them
// against a scripted fetch.

import {
  type AgentDraftOverride,
  type AgentDto,
  type AgentGrantDto,
  type AgentVersionDto,
  ApiRequestError,
  type ChatCitationDto,
  type KbDto,
  type McpServerDto,
  type RantaiApi,
  type TestHistoryTurn,
  type UpsertAgentGrantRequest,
} from "@rantai/api-client";
import { type Retraction, applyRedaction } from "../workspace/answerGuard";
import { type ToolCallTrace, applyToolEvent, settleToolCalls } from "../workspace/toolCalls";
import { type AgentDraft, type SaveOptions, draftToCreate, draftToUpdate } from "./agentDraft";

/** Follows `nextCursor` a bounded number of pages so a long list never spins forever. */
export async function allPages<T>(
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

/** A new agent starts unpublished, so only its editors see it. */
export function createAgentFromDraft(api: RantaiApi, draft: AgentDraft): Promise<AgentDto> {
  return api.createAgent(draftToCreate(draft));
}

export function saveAgentDraft(
  api: RantaiApi,
  id: string,
  draft: AgentDraft,
  publish: boolean,
  options: SaveOptions = {},
): Promise<AgentDto> {
  return api.updateAgent(id, draftToUpdate(draft, publish, options));
}

/** True when a save lost the optimistic-lock race: another editor saved a newer draft. */
export function isDraftConflict(err: unknown): boolean {
  return err instanceof ApiRequestError && err.status === 409;
}

// ---- Versions ----

export async function loadVersions(api: RantaiApi, agentId: string): Promise<AgentVersionDto[]> {
  const res = await api.listAgentVersions(agentId);
  return [...res.data].sort((a, b) => b.version - a.version);
}

/** Restores `versionId`'s config and publishes it as a new version; returns the updated agent. */
export function rollbackToVersion(
  api: RantaiApi,
  agentId: string,
  versionId: string,
  expectedDraftRevision: number | undefined,
): Promise<AgentDto> {
  return api.rollbackAgentVersion(agentId, versionId, expectedDraftRevision);
}

// ---- Test sandbox ----

/** The editor's live settings, so a test runs unsaved edits without a save. */
export function draftOverride(draft: AgentDraft): AgentDraftOverride {
  return {
    systemPrompt: draft.systemPrompt,
    modelId: draft.modelId,
    kbIds: draft.kbIds,
    toolIds: draft.toolIds,
    pipelineIds: draft.pipelineIds,
    citeSources: draft.citeSources,
    onlyFromSources: draft.onlyFromSources,
    memoryEnabled: draft.memoryEnabled,
    answerLength: draft.answerLength,
    refusedTopics: draft.refusedTopics,
  };
}

export interface TestTurnUpdate {
  reply: string;
  citations: ChatCitationDto[];
  /** The agent's tool steps so far, in call order. */
  toolCalls: readonly ToolCallTrace[];
  /** Set when the organization's rules or the model withdrew the reply; `reply` is then empty. */
  retracted: Retraction | null;
}

export interface TestTurnResult extends TestTurnUpdate {
  failed: boolean;
  /** The server's reason when the run failed, if it gave one. */
  reason: string | null;
  /** The model reached its output limit; `reply` is only the first part. */
  cutOff: boolean;
}

/**
 * One ephemeral sandbox turn: `POST /v1/agents/{id}/test` with the live draft and the earlier
 * turns. Nothing is written to chats or memory. Unlike chat, the stream has no user-echo delta,
 * so every delta is reply text.
 */
export async function runTestTurn(
  api: RantaiApi,
  agentId: string,
  draft: AgentDraft,
  content: string,
  history: readonly TestHistoryTurn[],
  onUpdate: (update: TestTurnUpdate) => void,
  signal?: AbortSignal,
): Promise<TestTurnResult> {
  let reply = "";
  let citations: ChatCitationDto[] = [];
  let toolCalls: readonly ToolCallTrace[] = [];
  let retracted: Retraction | null = null;
  let reason: string | null = null;
  const result = await api.testAgentStream(
    agentId,
    { content, history: [...history], draftOverride: draftOverride(draft) },
    (event) => {
      if (event.type === "retract") {
        if (event.slot !== 0) return;
        retracted = { reasonCode: event.reasonCode };
        reply = "";
        citations = [];
        toolCalls = [];
      } else if (retracted) return;
      else if (event.type === "redact") {
        if (event.slot !== 0) return;
        reply = applyRedaction(reply, event.start, event.end, event.label);
      } else if (event.type === "delta") reply += event.text;
      else if (event.type === "citations") citations = event.citations;
      else if (event.type === "failed") reason = event.reason || null;
      else if (event.type === "tool_call" || event.type === "tool_result") {
        toolCalls = applyToolEvent(toolCalls, event);
      } else return;
      onUpdate({ reply, citations, toolCalls, retracted });
    },
    signal,
  );
  toolCalls = settleToolCalls(toolCalls);
  const failed = result.outcome === "failed" && !retracted;
  return {
    reply,
    citations,
    toolCalls,
    retracted,
    failed,
    reason,
    cutOff: result.outcome === "truncated",
  };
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
