import { Badge, Button } from "@rantai/ui";
import type { CurrentUser } from "../../workspace/data";
import { Row, Section } from "../Row";

const SESSIONS = [
  { id: "s1", device: "Chrome on Linux", place: "Jakarta, ID", seen: "Active now", current: true },
  {
    id: "s2",
    device: "Chrome on macOS",
    place: "Jakarta, ID",
    seen: "Yesterday, 11:30",
    current: false,
  },
  {
    id: "s3",
    device: "Edge on Windows",
    place: "Bandung, ID",
    seen: "Nov 24, 09:42",
    current: false,
  },
];

export function AccountPane({ user }: { user: CurrentUser }) {
  return (
    <>
      <Section title="Profile">
        <div className="av-row">
          <span className="av-lg" aria-hidden="true">
            {user.name.slice(0, 1).toUpperCase()}
          </span>
          <div className="av-row__txt">
            <b>Profile photo</b>
            <span>PNG, JPEG, or WebP, up to 10 MB.</span>
          </div>
          <Button size="sm">Upload</Button>
        </div>
        <div className="grid-2">
          <label className="field">
            <span className="field__label">Full name</span>
            <input className="field__input" defaultValue={user.name} />
          </label>
          <label className="field">
            <span className="field__label">What should RantAI call you?</span>
            <input className="field__input" defaultValue={user.name} />
          </label>
        </div>
        <label className="field">
          <span className="field__label">Email</span>
          <input className="field__input" value={user.email} readOnly />
        </label>
      </Section>

      <Section
        title="Where you're signed in"
        description="Sign out of any device you don't recognize."
      >
        <table className="s-table">
          <thead>
            <tr>
              <th>Device</th>
              <th>Location</th>
              <th>Last active</th>
              <th>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {SESSIONS.map((s) => (
              <tr key={s.id}>
                <td>
                  <b>{s.device}</b>
                  {s.current ? (
                    <Badge tone="success" className="s-table__badge">
                      This device
                    </Badge>
                  ) : null}
                </td>
                <td>{s.place}</td>
                <td className="rai-muted">{s.seen}</td>
                <td className="s-table__end">
                  {s.current ? null : (
                    <Button size="sm" variant="ghost">
                      Sign out
                    </Button>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </Section>

      <Section>
        <Row label="Passkey" description="Sign in with Touch ID, Windows Hello, or a security key.">
          <Button size="sm">Add a passkey</Button>
        </Row>
        <Row label="Delete account" description="Removes your chats, memory, and files for good.">
          <Button size="sm" variant="danger">
            Delete account
          </Button>
        </Row>
      </Section>
    </>
  );
}
