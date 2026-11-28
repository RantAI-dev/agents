import { Badge, Button, Card, Icon } from "@rantai/ui";
import { PageHead } from "./PageHead";

const TEAMS = [
  {
    name: "Legal & Compliance",
    parent: "Organization",
    members: 28,
    source: "Synced from Entra ID",
  },
  {
    name: "Contract Review",
    parent: "Legal & Compliance",
    members: 11,
    source: "Synced from Entra ID",
  },
  {
    name: "Product & Engineering",
    parent: "Organization",
    members: 54,
    source: "Synced from Entra ID",
  },
  { name: "Finance & Ops", parent: "Organization", members: 31, source: "Managed here" },
];

const PEOPLE = [
  { name: "Shiro", email: "shiro@acme.co", team: "Product", role: "Admin" },
  { name: "Dina Pratama", email: "dina@acme.co", team: "Legal", role: "Member" },
  { name: "Maya Lestari", email: "maya@acme.co", team: "Product", role: "Agent Builder" },
];

export function PeopleSection() {
  return (
    <>
      <PageHead
        title="People & Teams"
        description="Everyone in your organization and the teams they belong to."
        actions={
          <Button variant="primary" size="sm" icon={<Icon name="plus" size={15} />}>
            Invite people
          </Button>
        }
      />
      <Card title="Teams">
        <table className="adm-tbl">
          <thead>
            <tr>
              <th>Team</th>
              <th>Part of</th>
              <th>Members</th>
              <th>Source</th>
            </tr>
          </thead>
          <tbody>
            {TEAMS.map((t) => (
              <tr key={t.name}>
                <td>
                  <b>{t.name}</b>
                </td>
                <td className="rai-muted">{t.parent}</td>
                <td className="num">{t.members}</td>
                <td>
                  <Badge>{t.source}</Badge>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </Card>
      <Card title="People" description="142 people">
        <table className="adm-tbl">
          <thead>
            <tr>
              <th>Name</th>
              <th>Team</th>
              <th>Role</th>
            </tr>
          </thead>
          <tbody>
            {PEOPLE.map((p) => (
              <tr key={p.email}>
                <td>
                  <b>{p.name}</b> <span className="rai-muted">{p.email}</span>
                </td>
                <td>{p.team}</td>
                <td>{p.role}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </Card>
    </>
  );
}
