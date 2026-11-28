import type { RoleRow } from "@rantai/api-client";
import { Badge, Button, Card, Icon, cx } from "@rantai/ui";
import { useId, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureOf, useResource } from "../../../lib/resource";
import { type AccessResult, FEATURES, PEOPLE, checkAccess } from "../accessCheck";
import { ADMIN_PERMISSIONS, type AdminAccess, canRead, canWrite, roleRequestFrom } from "../live";
import { LiveState, NoAccess } from "./LiveState";
import { PageHead } from "./PageHead";

const EMPTY = { data: [] as RoleRow[] };

function NewRoleForm({ api, onCreated }: { api: RantaiApi; onCreated: () => void }) {
  const [name, setName] = useState("");
  const [slug, setSlug] = useState("");
  const [perms, setPerms] = useState("");
  const [error, setError] = useState<string | null>(null);

  const submit = async () => {
    const parsed = roleRequestFrom(name, slug, perms);
    if (!parsed.ok) {
      setError(parsed.message);
      return;
    }
    try {
      await api.createAdminRole(parsed.body);
      setName("");
      setSlug("");
      setPerms("");
      setError(null);
      onCreated();
    } catch (err) {
      setError(failureOf(err).message);
    }
  };

  return (
    <form
      className="adm-inline"
      onSubmit={(event) => {
        event.preventDefault();
        void submit();
      }}
    >
      <input
        className="field__input"
        aria-label="Role name"
        placeholder="Role name"
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
      <input
        className="field__input"
        aria-label="Role id"
        placeholder="role-id"
        value={slug}
        onChange={(e) => setSlug(e.target.value)}
      />
      <input
        className="field__input"
        aria-label="Permissions"
        placeholder="chat.use, agents.create"
        value={perms}
        onChange={(e) => setPerms(e.target.value)}
      />
      <Button type="submit" size="sm" variant="primary">
        Create role
      </Button>
      {error ? (
        <p className="adm-live adm-live--danger" role="alert">
          {error}
        </p>
      ) : null}
    </form>
  );
}

function RolesCard({ api, access }: { api: RantaiApi; access: AdminAccess }) {
  const allowed = canRead(access, ADMIN_PERMISSIONS.rolesRead);
  const writable = canWrite(access, ADMIN_PERMISSIONS.rolesWrite);
  const [roles, reload] = useResource(
    (ok: boolean) => (ok ? api.listAdminRoles() : Promise.resolve(EMPTY)),
    allowed,
  );
  return (
    <Card title="Roles">
      {!allowed ? (
        <NoAccess icon="shield" what="roles" />
      ) : roles.kind !== "ready" ? (
        <LiveState resource={roles} icon="shield" what="roles" />
      ) : (
        <table className="adm-tbl">
          <thead>
            <tr>
              <th>Role</th>
              <th>Id</th>
              <th>Permissions</th>
            </tr>
          </thead>
          <tbody>
            {roles.data.data.map((r) => (
              <tr key={r.id}>
                <td>
                  <b>{r.name}</b>
                </td>
                <td className="rai-mono">{r.slug}</td>
                <td>
                  {r.permissions.length === 0 ? (
                    <span className="rai-muted">None</span>
                  ) : (
                    <span className="adm-perms">
                      {r.permissions.map((p) => (
                        <Badge key={p}>{p}</Badge>
                      ))}
                    </span>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {allowed && writable && roles.kind === "ready" ? (
        <NewRoleForm api={api} onCreated={reload} />
      ) : null}
    </Card>
  );
}

function CheckAccessPanel() {
  const personId = useId();
  const featureId = useId();
  const [person, setPerson] = useState(PEOPLE[0]?.id ?? "");
  const [feature, setFeature] = useState(FEATURES[2]?.id ?? "");
  const [result, setResult] = useState<AccessResult | null>(null);

  return (
    <Card
      title="Check access"
      description="See whether someone can use a feature, and which rule decides it. Nothing is changed."
    >
      <form
        className="check-form"
        onSubmit={(event) => {
          event.preventDefault();
          setResult(checkAccess(person, feature));
        }}
      >
        <label className="field" htmlFor={personId}>
          <span className="field__label">Person</span>
          <select
            id={personId}
            className="field__input"
            value={person}
            onChange={(e) => {
              setPerson(e.target.value);
              setResult(null);
            }}
          >
            {PEOPLE.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name} · {p.team}
              </option>
            ))}
          </select>
        </label>
        <label className="field" htmlFor={featureId}>
          <span className="field__label">Feature</span>
          <select
            id={featureId}
            className="field__input"
            value={feature}
            onChange={(e) => {
              setFeature(e.target.value);
              setResult(null);
            }}
          >
            {FEATURES.map((f) => (
              <option key={f.id} value={f.id}>
                {f.label}
              </option>
            ))}
          </select>
        </label>
        <Button type="submit" variant="primary">
          Check
        </Button>
      </form>
      {result ? (
        <output className={cx("check-result", result.allowed ? "is-yes" : "is-no")}>
          <b>
            <Icon name={result.allowed ? "check" : "x"} size={16} />
            {result.summary}
          </b>
          <ol className="check-steps">
            {result.steps.map((s) => (
              <li key={s.layer} className={s.passed ? "is-pass" : "is-fail"}>
                <span className="check-steps__layer">{s.layer}</span>
                <span>{s.detail}</span>
              </li>
            ))}
          </ol>
        </output>
      ) : null}
    </Card>
  );
}

export function RolesSection({ api, access }: { api: RantaiApi; access: AdminAccess }) {
  return (
    <>
      <PageHead
        title="Roles & Feature Access"
        description="Decide what each role can do. Teams and individual grants can narrow it further."
      />
      <RolesCard api={api} access={access} />
      <CheckAccessPanel />
    </>
  );
}
