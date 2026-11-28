// Access Check Simulator: a dry run of the server's 5-layer authorization
// (Platform → Tenant → Role → Scope → Grant) via `POST /v1/admin/access-check`. Nothing changes.

import type { AccessCheckRequest, AccessCheckResponse } from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";

export const REQUIRED_LEVELS = ["view", "edit", "admin"] as const;
export type RequiredLevel = (typeof REQUIRED_LEVELS)[number];

export const RESOURCE_KINDS = ["tenant", "agent", "prism", "kb", "mcp_server", "pipeline"] as const;

export interface AccessCheckDraft {
  userId: string;
  featureKey: string;
  permission: string;
  resourceKind: string;
  resourceId: string;
  requiredLevel: RequiredLevel;
  targetOrgUnitId: string;
}

export function accessCheckRequest(
  draft: AccessCheckDraft,
): { ok: true; body: AccessCheckRequest } | { ok: false; message: string } {
  const userId = draft.userId.trim();
  const featureKey = draft.featureKey.trim();
  const permission = draft.permission.trim();
  const resourceKind = draft.resourceKind.trim();
  const resourceId = draft.resourceId.trim();
  if (!userId) return { ok: false, message: "Pick a person." };
  if (!featureKey) return { ok: false, message: "Pick a feature." };
  if (!permission) return { ok: false, message: "Enter the permission to check." };
  if (!resourceKind || !resourceId) return { ok: false, message: "Name the resource." };
  const org = draft.targetOrgUnitId.trim();
  return {
    ok: true,
    body: {
      userId,
      featureKey,
      permission,
      resourceKind,
      resourceId,
      requiredLevel: draft.requiredLevel,
      ...(org ? { targetOrgUnitId: org } : {}),
    },
  };
}

export function runAccessCheck(
  api: RantaiApi,
  body: AccessCheckRequest,
): Promise<AccessCheckResponse> {
  return api.runAdminAccessCheck(body);
}

export interface DecisionCopy {
  title: string;
  detail: string;
  tone: "success" | "warning" | "danger";
}

/** What each server decision means, in the words the 5-layer model uses. */
export function decisionCopy(decision: string): DecisionCopy {
  switch (decision) {
    case "allow":
      return {
        title: "Allowed",
        detail: "Every layer passed: platform, tenant, role, scope and resource grant.",
        tone: "success",
      };
    case "deny_forbidden":
      return {
        title: "Denied · forbidden",
        detail:
          "They can see the resource, but the feature is off or their role or grant doesn't allow this action. Shown to them as 403.",
        tone: "warning",
      };
    case "deny_not_found":
      return {
        title: "Denied · not found",
        detail:
          "Their role, scope or grant doesn't let them see the resource at all. Shown to them as 404, so it never leaks that it exists.",
        tone: "danger",
      };
    default:
      return { title: decision, detail: "Unrecognized decision from the server.", tone: "danger" };
  }
}

export const AUTHZ_LAYERS = ["Platform", "Tenant", "Role", "Scope", "Grant"] as const;
