import type { RoleRow } from "@rantai/api-client";
import { Button, Card, Icon } from "@rantai/ui";
import { useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { useResource } from "../../../lib/resource";
import { ADMIN_PERMISSIONS, type AdminAccess, canRead, canWrite } from "../live";
import { permissionUniverse } from "../roles";
import { AccessCheckModal } from "./AccessCheckCard";
import { LiveState, NoAccess } from "./LiveState";
import { NewRoleModal } from "./NewRoleModal";
import { PageHead } from "./PageHead";

const EMPTY = { data: [] as RoleRow[] };
const PREVIEW = 3;

/** Count, the first few keys, and the rest behind a toggle: no wall of badges. */
export function PermissionSummary({ permissions }: { permissions: readonly string[] }) {
  const [open, setOpen] = useState(false);
  if (permissions.length === 0) return <span className="rai-muted">No permissions</span>;
  const shown = open ? permissions : permissions.slice(0, PREVIEW);
  const rest = permissions.length - PREVIEW;
  return (
    <span className="adm-perms">
      <span className="adm-perms__count">{permissions.length}</span>
      {shown.map((p) => (
        <code key={p} className="adm-chip">
          {p}
        </code>
      ))}
      {rest > 0 ? (
        <button
          type="button"
          className="adm-perms__more"
          aria-expanded={open}
          onClick={() => setOpen((o) => !o)}
        >
          {open ? "Show less" : `+${rest} more`}
        </button>
      ) : null}
    </span>
  );
}

export function RolesSection({
  api,
  access,
  features,
  tenantId,
}: {
  api: RantaiApi;
  access: AdminAccess;
  features: readonly string[];
  tenantId: string;
}) {
  const allowed = canRead(access, ADMIN_PERMISSIONS.rolesRead);
  const writable = canWrite(access, ADMIN_PERMISSIONS.rolesWrite);
  const [roles, reload] = useResource(
    (ok: boolean) => (ok ? api.listAdminRoles() : Promise.resolve(EMPTY)),
    allowed,
  );
  const [creating, setCreating] = useState(false);
  const [checking, setChecking] = useState(false);
  const rows = roles.kind === "ready" ? roles.data.data : [];

  return (
    <>
      <PageHead
        title="Roles & permissions"
        description="Decide what each role can do. Teams and individual grants can narrow it further."
        actions={
          <>
            <Button size="sm" variant="secondary" onClick={() => setChecking(true)}>
              Test access
            </Button>
            {allowed && writable ? (
              <Button
                size="sm"
                variant="primary"
                icon={<Icon name="plus" size={15} />}
                disabled={roles.kind !== "ready"}
                onClick={() => setCreating(true)}
              >
                New role
              </Button>
            ) : null}
          </>
        }
      />
      <Card headingLevel="h2" title="Roles">
        {!allowed ? (
          <NoAccess icon="shield" what="roles" />
        ) : roles.kind !== "ready" ? (
          <LiveState resource={roles} icon="shield" what="roles" />
        ) : (
          <div className="adm-tbl-wrap">
            <table className="adm-tbl">
              <thead>
                <tr>
                  <th scope="col">Role</th>
                  <th scope="col">Permissions</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((r) => (
                  <tr key={r.id}>
                    <td className="adm-tbl__lead">
                      <span className="adm-person">
                        <b>{r.name}</b>
                        <span className="adm-person__email rai-mono">{r.slug}</span>
                      </span>
                    </td>
                    <td>
                      <PermissionSummary permissions={r.permissions} />
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Card>
      {allowed && writable ? (
        <NewRoleModal
          api={api}
          open={creating}
          known={permissionUniverse(rows, access.permissions)}
          onClose={() => setCreating(false)}
          onCreated={() => {
            setCreating(false);
            reload();
          }}
        />
      ) : null}
      <AccessCheckModal
        api={api}
        open={checking}
        onClose={() => setChecking(false)}
        features={features}
        tenantId={tenantId}
      />
    </>
  );
}
