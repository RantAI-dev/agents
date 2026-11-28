import { Badge, Button, Card, Icon } from "@rantai/ui";
import { useState } from "react";
import { PageHead } from "./PageHead";

const DOMAIN = "acme.co";
const TXT_NAME = "_rantai-verify.acme.co";
const TXT_VALUE = "rantai-site-verification=7f3c9a1e52b84d06";

export function SsoSection() {
  const [copied, setCopied] = useState(false);
  const copy = () => {
    void navigator.clipboard?.writeText(TXT_VALUE).then(() => setCopied(true));
  };
  return (
    <>
      <PageHead
        title="SSO & Security"
        description="Let people sign in with your company account and keep sign-in rules in one place."
        actions={
          <Button variant="primary" size="sm" icon={<Icon name="plus" size={15} />}>
            Add provider
          </Button>
        }
      />
      <Card
        title="Company domain"
        description="Add this record at your DNS provider to prove you own the domain."
        actions={
          <Badge tone="warning" dot>
            Waiting for record
          </Badge>
        }
      >
        <dl className="dns">
          <div>
            <dt>Domain</dt>
            <dd className="rai-mono">{DOMAIN}</dd>
          </div>
          <div>
            <dt>Type</dt>
            <dd className="rai-mono">TXT</dd>
          </div>
          <div>
            <dt>Name</dt>
            <dd className="rai-mono">{TXT_NAME}</dd>
          </div>
          <div>
            <dt>Value</dt>
            <dd className="dns__value">
              <code className="rai-mono">{TXT_VALUE}</code>
              <Button
                size="sm"
                variant="ghost"
                icon={<Icon name="copy" size={14} />}
                onClick={copy}
              >
                {copied ? "Copied" : "Copy"}
              </Button>
            </dd>
          </div>
        </dl>
        <div>
          <Button size="sm">Check again</Button>
        </div>
      </Card>
      <Card title="Sign-in providers">
        <table className="adm-tbl">
          <thead>
            <tr>
              <th>Provider</th>
              <th>Domains</th>
              <th>Team sync</th>
              <th>Status</th>
            </tr>
          </thead>
          <tbody>
            <tr>
              <td>
                <b>Microsoft Entra ID</b>
              </td>
              <td className="rai-mono">acme.co</td>
              <td>On · 14 teams</td>
              <td>
                <Badge tone="success" dot>
                  Active
                </Badge>
              </td>
            </tr>
          </tbody>
        </table>
      </Card>
    </>
  );
}
