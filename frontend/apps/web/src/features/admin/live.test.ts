import { describe, expect, test } from "bun:test";
import type { AuditEventRow } from "@rantai/api-client";
import { errorEnvelope, json, mockApi } from "../../lib/testing";
import { filterAudit } from "./audit";
import {
  ADMIN_PERMISSIONS,
  accessFrom,
  auditEventFromRow,
  canRead,
  canWrite,
  roleRequestFrom,
} from "./live";

const USER_ID = "0193b5c2-0000-7000-8000-000000000201";

const ROW: AuditEventRow = {
  id: "0193b5c2-0000-7000-8000-000000000301",
  action: "admin.user.offboard",
  resourceKind: "user",
  resourceId: USER_ID,
  actorUserId: "0193b5c2-0000-7000-8000-000000000202",
  outcome: "allowed",
  requestId: "req-1",
  metadata: {},
  occurredAt: "2026-11-28T16:04:12.000Z",
  ipAddr: null,
};

describe("admin capability gating", () => {
  test("reads are attempted while capabilities load; writes need the permission", () => {
    const loading = accessFrom({ kind: "loading" });
    expect(canRead(loading, ADMIN_PERMISSIONS.usersRead)).toBe(true);
    expect(canWrite(loading, ADMIN_PERMISSIONS.usersWrite)).toBe(false);

    const viewer = accessFrom({
      kind: "ready",
      data: {
        tenantId: "t",
        userId: "u",
        authzEpoch: 1,
        features: {},
        permissions: ["users.read", "audit.read"],
      },
    });
    expect(canRead(viewer, ADMIN_PERMISSIONS.usersRead)).toBe(true);
    expect(canWrite(viewer, ADMIN_PERMISSIONS.usersWrite)).toBe(false);
    expect(canRead(viewer, ADMIN_PERMISSIONS.rolesRead)).toBe(false);

    const wildcard = accessFrom({
      kind: "ready",
      data: {
        tenantId: "t",
        userId: "u",
        authzEpoch: 1,
        features: {},
        permissions: ["*"],
      },
    });
    expect(canRead(wildcard, ADMIN_PERMISSIONS.auditRead)).toBe(true);
    expect(canWrite(wildcard, ADMIN_PERMISSIONS.usersWrite)).toBe(true);
    expect(canWrite(wildcard, ADMIN_PERMISSIONS.rolesWrite)).toBe(true);
  });
});

describe("admin users", () => {
  test("lists users and offboards by id", async () => {
    const { api, seen } = mockApi((req) =>
      req.method === "GET"
        ? json({
            data: [
              {
                userId: USER_ID,
                email: "dina@acme.co",
                displayName: "Dina Pratama",
                roleSlug: "member",
                status: "active",
                authzEpoch: 3,
              },
            ],
            nextCursor: null,
          })
        : json({ ok: true }),
    );
    const users = await api.listAdminUsers();
    expect(users.data[0]?.displayName).toBe("Dina Pratama");
    expect(await api.offboardAdminUser(USER_ID)).toEqual({ ok: true });
    expect(seen.map((s) => `${s.method} ${s.path}`)).toEqual([
      "GET /v1/admin/users",
      `POST /v1/admin/users/${USER_ID}/offboard`,
    ]);
  });

  test("403 surfaces as a forbidden error", async () => {
    const { api } = mockApi(() => errorEnvelope(403, "permission_denied", "No."));
    await expect(api.listAdminUsers()).rejects.toMatchObject({
      status: 403,
      code: "permission_denied",
    });
  });
});

describe("admin audit", () => {
  test("fetches a bounded page and maps wire rows for display", async () => {
    const { api, seen } = mockApi(() => json({ data: [ROW], nextCursor: null }));
    const page = await api.listAdminAuditEvents(100);
    expect(seen[0]?.path).toBe("/v1/admin/audit-events?limit=100");
    const events = page.data.map(auditEventFromRow);
    expect(events).toEqual([
      {
        id: ROW.id,
        at: "2026-11-28T16:04:12.000Z",
        actor: "0193b5c2…",
        category: "access",
        action: "admin.user.offboard",
        target: "user · 0193b5c2…",
        outcome: "allowed",
      },
    ]);
    expect(filterAudit(events, { query: "offboard", category: "access" })).toHaveLength(1);
    expect(
      auditEventFromRow({
        ...ROW,
        actorUserId: null,
        resourceId: null,
        action: "auth.login",
        outcome: "error",
      }),
    ).toMatchObject({
      actor: "System",
      category: "sign-in",
      target: "user",
      outcome: "error",
    });
  });
});

describe("new role form", () => {
  test("validates and normalizes", () => {
    expect(
      roleRequestFrom("Reviewer", "Contract-Reviewer", "chat.use, agents.create chat.use"),
    ).toEqual({
      ok: true,
      body: {
        name: "Reviewer",
        slug: "contract-reviewer",
        permissions: ["chat.use", "agents.create"],
      },
    });
    expect(roleRequestFrom("", "x", "").ok).toBe(false);
    expect(roleRequestFrom("Name", "1bad", "").ok).toBe(false);
  });
});
