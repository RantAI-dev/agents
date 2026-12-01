import type { McpDelegationDto, McpServerDto } from "@rantai/api-client";
import { Badge, Button, EmptyState, SelectMenu } from "@rantai/ui";
import { type FormEvent, useCallback, useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";
import { formatLocalTime } from "./tools";

const TARGET_KINDS = [
  { value: "user", label: "Workspace member (email)" },
  { value: "tenant", label: "Everyone in workspace" },
] as const;

type TargetKind = (typeof TARGET_KINDS)[number]["value"];

/** Explicit, revocable credential delegation UI for `shared_individual` MCP servers. */
export function McpDelegationsSection({
  api,
  server,
}: {
  api: RantaiApi;
  server: McpServerDto;
}) {
  const [delegations, setDelegations] = useState<McpDelegationDto[]>([]);
  const [loading, setLoading] = useState(true);
  const [kind, setKind] = useState<TargetKind>("user");
  const [email, setEmail] = useState("");
  const [toolId, setToolId] = useState("");
  const [expiresDays, setExpiresDays] = useState("30");
  const [busy, setBusy] = useState(false);
  const [confirmRevokeId, setConfirmRevokeId] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const res = await api.listMcpDelegations(server.id);
      setDelegations(res.data);
      setError(null);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setLoading(false);
    }
  }, [api, server.id]);

  useEffect(() => {
    void load();
  }, [load]);

  const toolOptions = [
    { value: "", label: "All tools on this server" },
    ...server.tools.map((t) => ({ value: t.id, label: t.toolName })),
  ];

  const handleGrant = async (event: FormEvent) => {
    event.preventDefault();
    if (kind === "user" && !email.trim()) {
      setError("Enter the teammate's email address.");
      return;
    }
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const days = Number(expiresDays);
      const expiresAt =
        Number.isFinite(days) && days > 0
          ? new Date(Date.now() + days * 86_400_000).toISOString()
          : undefined;
      await api.createMcpDelegation(server.id, {
        principalKind: kind,
        ...(kind === "user" ? { email: email.trim() } : {}),
        ...(toolId ? { toolId } : {}),
        ...(expiresAt ? { expiresAt } : {}),
      });
      setEmail("");
      setToolId("");
      setNotice("Credential delegation granted.");
      await load();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const handleRevoke = async (delegationId: string) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await api.revokeMcpDelegation(server.id, delegationId);
      setConfirmRevokeId(null);
      setNotice("Delegation revoked immediately.");
      await load();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const toolNameFor = (id?: string | null) =>
    id ? (server.tools.find((t) => t.id === id)?.toolName ?? id.slice(0, 8)) : "All tools";

  return (
    <div className="tl-divider-section">
      <div className="tl-section__head">
        <div>
          <h3 className="tl-subhead">Shared credential delegations</h3>
          <p className="tl-note">
            Grant explicit, auditable permission for teammates to execute tools using this
            server&apos;s shared individual sign-in. Revoking takes effect immediately.
          </p>
        </div>
      </div>

      <form className="tl-form" onSubmit={(e) => void handleGrant(e)}>
        <div className="cmodal__grid2">
          <div className="cmodal__field">
            <span>Delegate to</span>
            <SelectMenu
              ariaLabel="Delegation recipient type"
              value={kind}
              options={TARGET_KINDS}
              onChange={setKind}
            />
          </div>
          <div className="cmodal__field">
            <span>Tool scope</span>
            <SelectMenu
              ariaLabel="Delegation tool scope"
              value={toolId}
              options={toolOptions}
              onChange={setToolId}
            />
          </div>
        </div>
        <div className="cmodal__grid2">
          {kind === "user" ? (
            <label className="cmodal__field">
              <span>Member email</span>
              <input
                className="cmodal__input"
                type="email"
                autoComplete="off"
                placeholder="teammate@company.com"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
              />
            </label>
          ) : null}
          <label className="cmodal__field">
            <span>Expires in (days, optional)</span>
            <input
              className="cmodal__input"
              type="number"
              min={1}
              max={365}
              value={expiresDays}
              onChange={(e) => setExpiresDays(e.target.value)}
            />
          </label>
        </div>
        <div className="tl-form__actions">
          <Button size="sm" variant="primary" type="submit" disabled={busy}>
            {busy ? "Granting…" : "Grant delegation"}
          </Button>
        </div>
      </form>

      {notice ? (
        <output className="tl-ok" aria-live="polite">
          {notice}
        </output>
      ) : null}
      {error ? (
        <p className="tl-error" role="alert">
          {error}
        </p>
      ) : null}

      {loading ? (
        <div className="tl-skel" aria-busy="true" aria-label="Loading delegations" />
      ) : delegations.length === 0 ? (
        <EmptyState
          icon="users"
          title="No credential delegations"
          description="Only the credential owner can invoke tools until you grant a delegation."
        />
      ) : (
        <div className="tl-table-wrap">
          <table className="tl-table">
            <thead>
              <tr>
                <th scope="col">Recipient</th>
                <th scope="col">Scope</th>
                <th scope="col">Status</th>
                <th scope="col">Expires</th>
                <th scope="col">Actions</th>
              </tr>
            </thead>
            <tbody>
              {delegations.map((d) => (
                <tr key={d.id}>
                  <td>
                    <span>{d.label}</span>
                    {d.email && d.email !== d.label ? (
                      <span className="tl-field-hint">{d.email}</span>
                    ) : null}
                  </td>
                  <td className="rai-mono">{toolNameFor(d.toolId)}</td>
                  <td>
                    <Badge tone={d.active ? "success" : "neutral"} dot>
                      {d.active ? "Active" : d.revokedAt ? "Revoked" : "Expired"}
                    </Badge>
                  </td>
                  <td className="rai-mono">
                    {d.expiresAt ? formatLocalTime(d.expiresAt) : "No expiry"}
                  </td>
                  <td>
                    {d.active ? (
                      confirmRevokeId === d.id ? (
                        <span className="tl-card__actions">
                          <Button
                            size="sm"
                            variant="ghost"
                            disabled={busy}
                            onClick={() => setConfirmRevokeId(null)}
                          >
                            Cancel
                          </Button>
                          <Button
                            size="sm"
                            variant="danger"
                            disabled={busy}
                            onClick={() => void handleRevoke(d.id)}
                          >
                            Confirm revoke
                          </Button>
                        </span>
                      ) : (
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={busy}
                          aria-label={`Revoke delegation for ${d.label}`}
                          onClick={() => setConfirmRevokeId(d.id)}
                        >
                          Revoke
                        </Button>
                      )
                    ) : (
                      <span className="tl-note">—</span>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
