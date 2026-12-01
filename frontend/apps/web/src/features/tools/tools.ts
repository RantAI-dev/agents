import type {
  CreateMcpServerRequest,
  CreatePipelineRequest,
  McpApprovalDto,
  McpApprovalRequest,
  McpInvocationDto,
  McpServerDto,
  McpToolDto,
  PipelineDto,
  PipelineRunDto,
} from "@rantai/api-client";
import type { BadgeTone } from "@rantai/ui";
import type { RantaiApi } from "../../lib/api";

export const CREDENTIAL_MODES = [
  { value: "personal", label: "Personal" },
  { value: "shared_individual", label: "Shared (per user)" },
  { value: "tenant_service", label: "Workspace service" },
] as const;

export type CredentialMode = (typeof CREDENTIAL_MODES)[number]["value"];

export function credentialLabel(mode: string): string {
  return CREDENTIAL_MODES.find((m) => m.value === mode)?.label ?? mode;
}

/** Pins are full SHA-256 hex; the chip shows enough to compare by eye. */
export function shortPin(sha: string): string {
  return sha.length > 12 ? `${sha.slice(0, 12)}…` : sha;
}

/** Single canonical drift predicate used across ServerCard, Detail, Playground, and Admin. */
export function isToolDrifted(tool: McpToolDto): boolean {
  if (tool.catalogState === "drift") return true;
  return (
    Boolean(tool.approvedSchemaSha256) &&
    Boolean(tool.observedSchemaSha256) &&
    tool.approvedSchemaSha256 !== tool.observedSchemaSha256
  );
}

/** Human-readable localized timestamp (never raw UTC ISO slices). */
export function formatLocalTime(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return new Intl.DateTimeFormat(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  }).format(date);
}

/** Humanizes backend snake_case enums for user-facing labels. */
export function humanizeEnum(value: string): string {
  return value.replaceAll("_", " ").replace(/^\w/, (ch) => ch.toUpperCase());
}

/** Redirects only to validated http(s) URLs. */
export function navigateExternalUrl(url: string): boolean {
  if (!isHttpUrl(url)) return false;
  window.location.assign(url);
  return true;
}

export interface ServerDraft {
  name: string;
  endpointUrl: string;
  credentialMode: CredentialMode;
  toolName: string;
  toolDescription: string;
}

export const EMPTY_SERVER_DRAFT: ServerDraft = {
  name: "",
  endpointUrl: "",
  credentialMode: "personal",
  toolName: "",
  toolDescription: "",
};

export function isHttpUrl(value: string): boolean {
  try {
    const url = new URL(value);
    return url.protocol === "https:" || url.protocol === "http:";
  } catch {
    return false;
  }
}

export function serverRequest(draft: ServerDraft): CreateMcpServerRequest | null {
  const name = draft.name.trim();
  const endpointUrl = draft.endpointUrl.trim();
  if (!name || !isHttpUrl(endpointUrl)) return null;
  const toolName = draft.toolName.trim();
  const description = draft.toolDescription.trim();
  return {
    name,
    endpointUrl,
    credentialMode: draft.credentialMode,
    ...(toolName ? { tools: [{ toolName, ...(description ? { description } : {}) }] } : {}),
  };
}

export async function connectServer(
  api: RantaiApi,
  list: readonly McpServerDto[],
  draft: ServerDraft,
): Promise<McpServerDto[] | null> {
  const body = serverRequest(draft);
  if (!body) return null;
  const created = await api.createMcpServer(body);
  return [created, ...list.filter((s) => s.id !== created.id)];
}

function swap(list: readonly McpServerDto[], next: McpServerDto): McpServerDto[] {
  return list.map((s) => (s.id === next.id ? next : s));
}

export async function setServerEnabled(
  api: RantaiApi,
  list: readonly McpServerDto[],
  id: string,
  isEnabled: boolean,
): Promise<McpServerDto[]> {
  return swap(list, await api.updateMcpServer(id, { isEnabled }));
}

export async function syncServer(
  api: RantaiApi,
  list: readonly McpServerDto[],
  id: string,
): Promise<McpServerDto[]> {
  return swap(list, await api.syncMcpServer(id));
}

export async function setToolDelegated(
  api: RantaiApi,
  list: readonly McpServerDto[],
  serverId: string,
  tool: McpToolDto,
  isDelegatedEnabled: boolean,
): Promise<McpServerDto[]> {
  const next = await api.updateMcpServer(serverId, {
    toolUpdates: [{ toolId: tool.id, isDelegatedEnabled }],
  });
  return swap(list, next);
}

export type ApprovalPolicy = "automatic" | "ask" | "disabled";

export const APPROVAL_POLICIES: ReadonlyArray<{
  value: ApprovalPolicy;
  label: string;
  tone: BadgeTone;
}> = [
  { value: "automatic", label: "Automatic", tone: "success" },
  { value: "ask", label: "Ask", tone: "warning" },
  { value: "disabled", label: "Disabled", tone: "neutral" },
];

/** Unknown values read as `ask`, the server's default and the safe reading of a typo. */
export function asApprovalPolicy(value: string): ApprovalPolicy {
  return value === "automatic" || value === "disabled" ? value : "ask";
}

export function policyInfo(value: string): { label: string; tone: BadgeTone } {
  const policy = asApprovalPolicy(value);
  const found = APPROVAL_POLICIES.find((p) => p.value === policy);
  return found ?? { label: "Ask", tone: "warning" };
}

export async function setToolPolicy(
  api: RantaiApi,
  list: readonly McpServerDto[],
  serverId: string,
  tool: McpToolDto,
  approvalPolicy: ApprovalPolicy,
): Promise<McpServerDto[]> {
  const next = await api.updateMcpServer(serverId, {
    toolUpdates: [{ toolId: tool.id, approvalPolicy }],
  });
  return swap(list, next);
}

/** Case-insensitive match on server name, endpoint, or any tool's name or description. */
export function filterServers(list: readonly McpServerDto[], query: string): McpServerDto[] {
  const q = query.trim().toLowerCase();
  if (!q) return [...list];
  return list.filter(
    (s) =>
      s.name.toLowerCase().includes(q) ||
      s.endpointUrl.toLowerCase().includes(q) ||
      s.tools.some(
        (t) => t.toolName.toLowerCase().includes(q) || t.description.toLowerCase().includes(q),
      ),
  );
}

export async function disconnectServer(
  api: RantaiApi,
  list: readonly McpServerDto[],
  id: string,
): Promise<McpServerDto[]> {
  await api.deleteMcpServer(id);
  return list.filter((s) => s.id !== id);
}

export type ApprovalState = "active" | "consumed" | "expired";

export function approvalState(a: McpApprovalDto, nowUnix: number): ApprovalState {
  if (a.consumedAt) return "consumed";
  return a.expiresAtUnix <= nowUnix ? "expired" : "active";
}

export const APPROVAL_TONE: Record<ApprovalState, { label: string; tone: BadgeTone }> = {
  active: { label: "Active", tone: "accent" },
  consumed: { label: "Consumed", tone: "neutral" },
  expired: { label: "Expired", tone: "warning" },
};

export function formatExpiry(unix: number, nowUnix: number): string {
  const delta = unix - nowUnix;
  if (delta <= 0) return new Date(unix * 1000).toISOString().replace("T", " ").slice(0, 16);
  if (delta < 60) return `in ${delta}s`;
  return `in ${Math.round(delta / 60)}m`;
}

export function parseArgs(text: string): { ok: true; value: unknown } | { ok: false } {
  try {
    return { ok: true, value: JSON.parse(text.trim() || "{}") };
  } catch {
    return { ok: false };
  }
}

export interface MintInput {
  server: McpServerDto;
  tool: McpToolDto;
  args: unknown;
  /** Arguments sent at verify time; differing from `args` must fail verification. */
  verifyArgs: unknown;
  ttlSeconds: number;
}

/** Mints a single-use approval bound to the JCS hash of `args`, then verifies it once. */
export async function mintAndVerify(
  api: RantaiApi,
  input: MintInput,
): Promise<{ approvalId: string; verified: boolean; expiresAtUnix: number }> {
  const binding = {
    serverId: input.server.id,
    toolName: input.tool.toolName,
    toolSchemaSha256: input.tool.schemaSha256,
    resourceVersion: 1,
  };
  const minted = await api.createMcpApproval({
    ...binding,
    args: input.args,
    ttlSeconds: input.ttlSeconds,
  });
  const { verified } = await api.verifyMcpApproval({
    ...binding,
    approvalId: minted.approvalId,
    resourceVersion: minted.resourceVersion,
    args: input.verifyArgs,
  });
  return { approvalId: minted.approvalId, verified, expiresAtUnix: minted.expiresAtUnix };
}

type PipelineStepDto = CreatePipelineRequest["steps"][number];

export const MAX_STEPS = 4;

let nextStepUid = 1;
function makeStepKey(): string {
  nextStepUid += 1;
  return `st-${nextStepUid}`;
}

export interface StepDraft {
  clientId?: string;
  name: string;
  toolName: string;
  requiresApproval: boolean;
  serverId?: string;
  toolId?: string;
  kbIds?: string[];
  inputMapping?: string;
}

export interface PipelineDraft {
  name: string;
  description: string;
  steps: StepDraft[];
}

export function newStep(n: number): StepDraft {
  return { clientId: makeStepKey(), name: `Step ${n}`, toolName: "echo", requiresApproval: false };
}

export function emptyPipelineDraft(): PipelineDraft {
  return { name: "", description: "", steps: [newStep(1)] };
}

export function draftFromPipeline(pipeline: PipelineDto): PipelineDraft {
  return {
    name: pipeline.name,
    description: pipeline.description,
    steps: pipeline.steps.map((s) => ({
      clientId: makeStepKey(),
      name: s.name,
      toolName: s.toolName,
      requiresApproval: Boolean(s.requiresApproval),
      ...(s.serverId ? { serverId: s.serverId } : {}),
      ...(s.toolId ? { toolId: s.toolId } : {}),
      ...(s.kbIds && s.kbIds.length > 0 ? { kbIds: [...s.kbIds] } : {}),
      ...(s.inputMapping !== undefined && s.inputMapping !== null
        ? { inputMapping: JSON.stringify(s.inputMapping) }
        : {}),
    })),
  };
}

export function addStep(draft: PipelineDraft): PipelineDraft {
  if (draft.steps.length >= MAX_STEPS) return draft;
  return { ...draft, steps: [...draft.steps, newStep(draft.steps.length + 1)] };
}

export function removeStep(draft: PipelineDraft, at: number): PipelineDraft {
  if (draft.steps.length <= 1) return draft;
  return { ...draft, steps: draft.steps.filter((_, i) => i !== at) };
}

export function moveStep(draft: PipelineDraft, from: number, delta: -1 | 1): PipelineDraft {
  const to = from + delta;
  if (to < 0 || to >= draft.steps.length) return draft;
  const next = [...draft.steps];
  const item = next[from];
  const swapWith = next[to];
  if (!item || !swapWith) return draft;
  next[from] = swapWith;
  next[to] = item;
  return { ...draft, steps: next };
}

export function pipelineDraftError(draft: PipelineDraft): string | null {
  if (!draft.name.trim()) return "Enter a pipeline name.";
  if (draft.steps.length === 0 || draft.steps.length > MAX_STEPS) {
    return `A pipeline must have between 1 and ${MAX_STEPS} steps.`;
  }
  for (let i = 0; i < draft.steps.length; i += 1) {
    const s = draft.steps[i];
    if (!s?.name.trim()) return `Step ${i + 1} needs a name.`;
    if (s.inputMapping?.trim() && !parseArgs(s.inputMapping).ok) {
      return `Step ${i + 1} input mapping must be valid JSON.`;
    }
  }
  return null;
}

export function updateStep(
  draft: PipelineDraft,
  at: number,
  patch: Partial<StepDraft>,
): PipelineDraft {
  return { ...draft, steps: draft.steps.map((s, i) => (i === at ? { ...s, ...patch } : s)) };
}

export function pipelineSteps(draft: PipelineDraft): PipelineStepDto[] | null {
  if (!draft.name.trim() || draft.steps.length === 0 || draft.steps.length > MAX_STEPS) return null;
  const steps: PipelineStepDto[] = [];
  for (let index = 0; index < draft.steps.length; index += 1) {
    const s = draft.steps[index];
    if (!s || !s.name.trim()) return null;
    let parsedMapping: unknown;
    if (s.inputMapping?.trim()) {
      const parsed = parseArgs(s.inputMapping);
      if (!parsed.ok) return null;
      parsedMapping = parsed.value;
    }
    steps.push({
      index,
      name: s.name.trim(),
      toolName: s.toolName.trim() || "echo",
      requiresApproval: s.requiresApproval,
      ...(s.serverId ? { serverId: s.serverId } : {}),
      ...(s.toolId ? { toolId: s.toolId } : {}),
      ...(s.kbIds && s.kbIds.length > 0 ? { kbIds: s.kbIds } : {}),
      ...(parsedMapping !== undefined ? { inputMapping: parsedMapping } : {}),
    });
  }
  return steps;
}

export async function savePipeline(
  api: RantaiApi,
  list: readonly PipelineDto[],
  draft: PipelineDraft,
): Promise<PipelineDto[] | null> {
  const steps = pipelineSteps(draft);
  if (!steps) return null;
  const description = draft.description.trim();
  const created = await api.createPipeline({
    name: draft.name.trim(),
    steps,
    ...(description ? { description } : {}),
  });
  return [created, ...list.filter((p) => p.id !== created.id)];
}

export async function updatePipelineDef(
  api: RantaiApi,
  list: readonly PipelineDto[],
  id: string,
  draft: PipelineDraft,
): Promise<PipelineDto[] | null> {
  const steps = pipelineSteps(draft);
  if (!steps) return null;
  const updated = await api.updatePipeline(id, {
    name: draft.name.trim(),
    description: draft.description.trim(),
    steps,
  });
  return list.map((p) => (p.id === updated.id ? updated : p));
}

export async function approveAndResumePipelineRun(
  api: RantaiApi,
  run: PipelineRunDto,
): Promise<PipelineRunDto> {
  const waiting = run.stepStates.find((st) => st.status === "awaiting_approval");
  if (!waiting) return api.resumePipelineRun(run.id, {});
  if (waiting.invocationId) {
    await api.decideMcpRequest(waiting.invocationId, { decision: "approved" });
    return api.resumePipelineRun(run.id, {});
  }
  return api.resumePipelineRun(run.id, { approvedStepIndices: [waiting.index] });
}

export async function removePipeline(
  api: RantaiApi,
  list: readonly PipelineDto[],
  id: string,
): Promise<PipelineDto[]> {
  await api.deletePipeline(id);
  return list.filter((p) => p.id !== id);
}

/** Runs a pipeline; approval-gated steps run only when their index is in `approved`. */
export function startRun(
  api: RantaiApi,
  id: string,
  approved: readonly number[] = [],
): Promise<PipelineRunDto> {
  return api.runPipeline(id, approved.length > 0 ? { approvedStepIndices: [...approved] } : {});
}

const NIL_UUID = "00000000-0000-0000-0000-000000000000";

/** Approves (and optionally executes directly) a durable `mcp_invocations` request. */
export async function approveToolRequest(
  api: RantaiApi,
  req: McpApprovalRequest,
  options?: { execute?: boolean },
): Promise<McpInvocationDto | null> {
  if (req.invocationId && req.invocationId !== NIL_UUID) {
    return api.decideMcpRequest(req.invocationId, {
      decision: "approved",
      ...(options?.execute ? { execute: true } : {}),
      ...(req.securityRevision !== undefined ? { expectedRevision: req.securityRevision } : {}),
    });
  }
  await api.createMcpApproval({
    serverId: req.serverId,
    toolName: req.toolName,
    resourceVersion: req.resourceVersion,
    toolSchemaSha256: req.toolSchemaSha256,
    args: req.args,
  });
  return null;
}

/** Persists denial on a durable `mcp_invocations` request when an invocation id is attached. */
export async function denyToolRequest(api: RantaiApi, req: McpApprovalRequest): Promise<void> {
  if (!req.invocationId || req.invocationId === NIL_UUID) return;
  await api.decideMcpRequest(req.invocationId, {
    decision: "denied",
    ...(req.securityRevision !== undefined ? { expectedRevision: req.securityRevision } : {}),
  });
}

export function runTone(status: string): { label: string; tone: BadgeTone } {
  switch (status) {
    case "succeeded":
      return { label: "Succeeded", tone: "success" };
    case "awaiting_approval":
      return { label: "Awaiting approval", tone: "warning" };
    case "failed":
      return { label: "Failed", tone: "danger" };
    case "running":
      return { label: "Running", tone: "accent" };
    case "cancelled":
      return { label: "Cancelled", tone: "neutral" };
    case "outcome_unknown":
      return { label: "Outcome unknown", tone: "warning" };
    default:
      return { label: "Pending", tone: "neutral" };
  }
}
