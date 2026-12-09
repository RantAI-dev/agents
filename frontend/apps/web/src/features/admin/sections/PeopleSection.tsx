import type { AdminUserRow, OrgUnitRow, RoleRow } from "@rantai/api-client";
import { Badge, Button, Card, EmptyState, Icon, SelectMenu } from "@rantai/ui";
import { useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureOf, useResource } from "../../../lib/resource";
import { ADMIN_PERMISSIONS, type AdminAccess, canRead, canWrite } from "../live";
import { filterPeople, roleName, statusBadge } from "../people";
import { InviteModal } from "./InviteForm";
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
    <Card headingLevel="h2" title="Teams">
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
              <SelectMenu
                ariaLabel="Part of"
                value={parentId}
                options={[
                  { value: "", label: "Organization" },
                  ...rows.map((u) => ({ value: u.id, label: u.name })),
                ]}
                onChange={setParentId}
              />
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

function PeopleCard({
  api,
  access,
  roles,
  generation,
}: {
  api: RantaiApi;
  access: AdminAccess;
  roles: readonly RoleRow[];
  /** Bumped after an invite so the table refetches. */
  generation: number;
}) {
  const allowed = canRead(access, ADMIN_PERMISSIONS.usersRead);
  const writable = canWrite(access, ADMIN_PERMISSIONS.usersWrite);
  const [users, reload] = useResource(
    (key: string) => (key.startsWith("1") ? api.listAdminUsers() : Promise.resolve(EMPTY)),
    `${allowed ? 1 : 0}:${generation}`,
  );
  const [query, setQuery] = useState("");
  const [confirming, setConfirming] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const rows: AdminUserRow[] = users.kind === "ready" ? users.data.data : [];
  const shown = filterPeople(rows, query);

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
      headingLevel="h2"
      title="People"
      {...(users.kind === "ready"
        ? { description: `${rows.length} ${rows.length === 1 ? "person" : "people"}` }
        : {})}
      actions={
        allowed && rows.length > 0 ? (
          <div className="adm-toolbar">
            <input
              type="search"
              className="field__input adm-search"
              placeholder="Search name or email"
              aria-label="Search people"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>
        ) : undefined
      }
    >
      {!allowed ? (
        <NoAccess icon="users" what="people" />
      ) : users.kind !== "ready" ? (
        <LiveState resource={users} icon="users" what="people" />
      ) : shown.length === 0 ? (
        <EmptyState
          icon="search"
          title={rows.length === 0 ? "No people yet" : "No one matches"}
          description={
            rows.length === 0 ? "Invite someone to get started." : "Try another name or email."
          }
        />
      ) : (
        <div className="adm-tbl-wrap">
          <table className="adm-tbl">
            <thead>
              <tr>
                <th scope="col">Person</th>
                <th scope="col">Role</th>
                <th scope="col">Status</th>
                <th scope="col">
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {shown.map((p) => {
                const status = statusBadge(p.status);
                return (
                  <tr key={p.userId}>
                    <td>
                      <span className="adm-person">
                        <b>{p.displayName}</b>
                        <span className="adm-person__email">{p.email}</span>
                      </span>
                    </td>
                    <td>{roleName(p.roleSlug, roles)}</td>
                    <td>
                      <Badge tone={status.tone} dot>
                        {status.label}
                      </Badge>
                    </td>
                    <td className="adm-tbl__end">
                      {writable && p.status === "active" ? (
                        confirming === p.userId ? (
                          <span className="adm-row-actions">
                            <Button size="sm" variant="ghost" onClick={() => setConfirming(null)}>
                              Keep
                            </Button>
                            <Button
                              size="sm"
                              variant="danger"
                              onClick={() => void offboard(p.userId)}
                            >
                              Confirm offboard
                            </Button>
                          </span>
                        ) : (
                          <Button size="sm" variant="ghost" onClick={() => setConfirming(p.userId)}>
                            Offboard
                          </Button>
                        )
                      ) : null}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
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
  const rolesReadable = canRead(access, ADMIN_PERMISSIONS.rolesRead);
  const [rolesRes] = useResource(
    (ok: boolean) => (ok ? api.listAdminRoles() : Promise.resolve({ data: [] as RoleRow[] })),
    rolesReadable,
  );
  const roles = rolesRes.kind === "ready" ? rolesRes.data.data : [];
  const [inviting, setInviting] = useState(initialInviting && canInvite);
  const [generation, setGeneration] = useState(0);
  return (
    <>
      <PageHead
        title="People & teams"
        description="Everyone in your organization and the teams they belong to."
        actions={
          canInvite ? (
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
      <PeopleCard api={api} access={access} roles={roles} generation={generation} />
      <TeamsCard api={api} access={access} />
      {canInvite ? (
        <InviteModal
          api={api}
          open={inviting}
          roles={roles}
          onInvited={() => setGeneration((g) => g + 1)}
          onClose={() => setInviting(false)}
        />
      ) : null}
    </>
  );
}
