import type { AdminUserRow, OrgUnitRow } from "@rantai/api-client";
import { Badge, Button, Card, Icon } from "@rantai/ui";
import { useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureOf, useResource } from "../../../lib/resource";
import { ADMIN_PERMISSIONS, type AdminAccess, canRead, canWrite } from "../live";
import { InviteForm } from "./InviteForm";
import { LiveState, NoAccess } from "./LiveState";
import { PageHead } from "./PageHead";

const EMPTY = { data: [] as never[] };

function TeamsCard({ api, access }: { api: RantaiApi; access: AdminAccess }) {
  const allowed = canRead(access, ADMIN_PERMISSIONS.orgUnitsRead);
  const writable = canWrite(access, ADMIN_PERMISSIONS.orgUnitsWrite);
  const [units, reload] = useResource(
    (ok: boolean) => (ok ? api.listAdminOrgUnits() : Promise.resolve(EMPTY)),
    allowed,
  );
  const [name, setName] = useState("");
  const [parentId, setParentId] = useState("");
  const [error, setError] = useState<string | null>(null);
  const rows: OrgUnitRow[] = units.kind === "ready" ? units.data.data : [];
  const nameOf = (id: string | null | undefined) =>
    rows.find((u) => u.id === id)?.name ?? "Organization";

  const create = async () => {
    if (!name.trim()) return;
    try {
      await api.createAdminOrgUnit({ name: name.trim(), parentId: parentId || null });
      setName("");
      setParentId("");
      setError(null);
      reload();
    } catch (err) {
      setError(failureOf(err).message);
    }
  };

  return (
    <Card title="Teams">
      {!allowed ? (
        <NoAccess icon="users" what="teams" />
      ) : units.kind !== "ready" ? (
        <LiveState resource={units} icon="users" what="teams" />
      ) : (
        <>
          <table className="adm-tbl">
            <thead>
              <tr>
                <th>Team</th>
                <th>Part of</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((t) => (
                <tr key={t.id}>
                  <td>
                    <b>{t.name}</b>
                  </td>
                  <td className="rai-muted">{nameOf(t.parentId)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {writable ? (
            <form
              className="adm-inline"
              onSubmit={(event) => {
                event.preventDefault();
                void create();
              }}
            >
              <input
                className="field__input"
                aria-label="New team name"
                placeholder="New team name"
                value={name}
                onChange={(e) => setName(e.target.value)}
              />
              <select
                className="field__input"
                aria-label="Part of"
                value={parentId}
                onChange={(e) => setParentId(e.target.value)}
              >
                <option value="">Organization</option>
                {rows.map((u) => (
                  <option key={u.id} value={u.id}>
                    {u.name}
                  </option>
                ))}
              </select>
              <Button type="submit" size="sm" disabled={!name.trim()}>
                Add team
              </Button>
            </form>
          ) : null}
          {error ? (
            <p className="adm-live adm-live--danger" role="alert">
              {error}
            </p>
          ) : null}
        </>
      )}
    </Card>
  );
}

function PeopleCard({ api, access }: { api: RantaiApi; access: AdminAccess }) {
  const allowed = canRead(access, ADMIN_PERMISSIONS.usersRead);
  const writable = canWrite(access, ADMIN_PERMISSIONS.usersWrite);
  const [users, reload] = useResource(
    (ok: boolean) => (ok ? api.listAdminUsers() : Promise.resolve(EMPTY)),
    allowed,
  );
  const [confirming, setConfirming] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const rows: AdminUserRow[] = users.kind === "ready" ? users.data.data : [];

  const offboard = async (userId: string) => {
    setConfirming(null);
    try {
      await api.offboardAdminUser(userId);
      setError(null);
      reload();
    } catch (err) {
      setError(failureOf(err).message);
    }
  };

  return (
    <Card
      title="People"
      {...(users.kind === "ready" ? { description: `${rows.length} people` } : {})}
    >
      {!allowed ? (
        <NoAccess icon="users" what="people" />
      ) : users.kind !== "ready" ? (
        <LiveState resource={users} icon="users" what="people" />
      ) : (
        <table className="adm-tbl">
          <thead>
            <tr>
              <th>Name</th>
              <th>Role</th>
              <th>Status</th>
              <th>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {rows.map((p) => (
              <tr key={p.userId}>
                <td>
                  <b>{p.displayName}</b> <span className="rai-muted">{p.email}</span>
                </td>
                <td>{p.roleSlug}</td>
                <td>
                  <Badge tone={p.status === "active" ? "success" : "neutral"}>{p.status}</Badge>
                </td>
                <td className="adm-tbl__end">
                  {writable && p.status === "active" ? (
                    confirming === p.userId ? (
                      <Button size="sm" variant="danger" onClick={() => void offboard(p.userId)}>
                        Confirm offboard
                      </Button>
                    ) : (
                      <Button size="sm" variant="ghost" onClick={() => setConfirming(p.userId)}>
                        Offboard
                      </Button>
                    )
                  ) : null}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {error ? (
        <p className="adm-live adm-live--danger" role="alert">
          {error}
        </p>
      ) : null}
    </Card>
  );
}

export function PeopleSection({
  api,
  access,
  initialInviting = false,
}: {
  api: RantaiApi;
  access: AdminAccess;
  initialInviting?: boolean;
}) {
  const canInvite = canWrite(access, ADMIN_PERMISSIONS.usersWrite);
  const [inviting, setInviting] = useState(initialInviting && canInvite);
  // Bumped after an invite so the people table remounts and refetches.
  const [generation, setGeneration] = useState(0);
  return (
    <>
      <PageHead
        title="People & Teams"
        description="Everyone in your organization and the teams they belong to."
        actions={
          canInvite && !inviting ? (
            <Button
              variant="primary"
              size="sm"
              icon={<Icon name="plus" size={15} />}
              onClick={() => setInviting(true)}
            >
              Invite people
            </Button>
          ) : undefined
        }
      />
      {inviting ? (
        <InviteForm
          api={api}
          onInvited={() => setGeneration((g) => g + 1)}
          onClose={() => setInviting(false)}
        />
      ) : null}
      <TeamsCard api={api} access={access} />
      <PeopleCard key={generation} api={api} access={access} />
    </>
  );
}
