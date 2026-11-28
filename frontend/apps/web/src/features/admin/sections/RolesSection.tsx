import { Badge, Button, Card, Icon, cx } from "@rantai/ui";
import { useId, useState } from "react";
import { type AccessResult, FEATURES, PEOPLE, checkAccess } from "../accessCheck";
import { PageHead } from "./PageHead";

const ROLES = [
  { name: "Admin", people: 4, can: "Everything, including this console", source: "Built in" },
  { name: "Agent Builder", people: 19, can: "Create and share agents", source: "Custom" },
  { name: "Member", people: 112, can: "Chat and use shared agents", source: "Default" },
];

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

export function RolesSection() {
  return (
    <>
      <PageHead
        title="Roles & Feature Access"
        description="Decide what each role can do. Teams and individual grants can narrow it further."
        actions={
          <Button variant="primary" size="sm" icon={<Icon name="plus" size={15} />}>
            New role
          </Button>
        }
      />
      <Card title="Roles">
        <table className="adm-tbl">
          <thead>
            <tr>
              <th>Role</th>
              <th>People</th>
              <th>Can</th>
              <th>Type</th>
            </tr>
          </thead>
          <tbody>
            {ROLES.map((r) => (
              <tr key={r.name}>
                <td>
                  <b>{r.name}</b>
                </td>
                <td className="num">{r.people}</td>
                <td>{r.can}</td>
                <td>
                  <Badge>{r.source}</Badge>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </Card>
      <CheckAccessPanel />
    </>
  );
}
