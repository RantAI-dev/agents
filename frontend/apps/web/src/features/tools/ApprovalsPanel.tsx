import type { McpApprovalDto, McpInvocationDto, McpServerDto } from "@rantai/api-client";
import { Badge, Button, Icon } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureCopy, failureOf, useResource } from "../../lib/resource";
import { APPROVAL_TONE, approvalState, formatExpiry, mintAndVerify, parseArgs } from "./tools";

function decisionTone(decision: string): "warning" | "success" | "danger" | "neutral" {
  switch (decision) {
    case "pending":
      return "warning";
    case "approved":
      return "success";
    case "denied":
      return "danger";
    default:
      return "neutral";
  }
}

export function PendingInvocationList({
  requests,
  busyId,
  onDecide,
}: {
  requests: readonly McpInvocationDto[];
  busyId: string | null;
  onDecide: (req: McpInvocationDto, decision: "approved" | "denied") => void;
}) {
  if (requests.length === 0) {
    return <p className="tl-note">No pending approval requests.</p>;
  }
  return (
    <ul className="tl-cards">
      {requests.map((req) => {
        const busy = busyId === req.id;
        return (
          <li key={req.id} className="tl-card">
            <div className="tl-card__head">
              <span className="tl-tile" aria-hidden="true">
                <Icon name="lock" size={15} />
              </span>
              <div className="tl-card__meta">
                <span className="tl-card__name">
                  {req.serverName} · <span className="rai-mono">{req.toolName}</span>
                </span>
                <span className="tl-card__sub">
                  Origin: {req.originKind} · Rev {req.securityRevision} · Expires{" "}
                  {req.expiresAt.replace("T", " ").slice(0, 16)}
                </span>
              </div>
              <Badge tone="warning" dot>
                Pending
              </Badge>
              <Button
                size="sm"
                variant="ghost"
                disabled={busy}
                onClick={() => onDecide(req, "denied")}
              >
                Deny
              </Button>
              <Button
                size="sm"
                variant="primary"
                disabled={busy}
                onClick={() => onDecide(req, "approved")}
              >
                {busy ? "Saving…" : "Approve"}
              </Button>
            </div>
            <pre className="tl-pre rai-mono">{JSON.stringify(req.argsPreview ?? {}, null, 2)}</pre>
          </li>
        );
      })}
    </ul>
  );
}

export function InvocationHistoryRows({ requests }: { requests: readonly McpInvocationDto[] }) {
  if (requests.length === 0) return null;
  return (
    <table className="tl-table">
      <thead>
        <tr>
          <th scope="col">Tool</th>
          <th scope="col">Origin</th>
          <th scope="col">Decision</th>
          <th scope="col">Execution</th>
          <th scope="col">Created</th>
        </tr>
      </thead>
      <tbody>
        {requests.map((r) => (
          <tr key={r.id}>
            <td>
              {r.serverName} · <span className="rai-mono">{r.toolName}</span>
            </td>
            <td>{r.originKind}</td>
            <td>
              <Badge tone={decisionTone(r.decision)} dot>
                {r.decision}
              </Badge>
            </td>
            <td>{r.executionState}</td>
            <td className="rai-mono">{r.createdAt.replace("T", " ").slice(0, 16)}</td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

export function ApprovalRows({
  approvals,
  nowUnix,
}: {
  approvals: readonly McpApprovalDto[];
  nowUnix: number;
}) {
  if (approvals.length === 0) return <p className="tl-note">No approvals yet.</p>;
  return (
    <table className="tl-table">
      <thead>
        <tr>
          <th scope="col">Tool</th>
          <th scope="col">Status</th>
          <th scope="col">Version</th>
          <th scope="col">Expires</th>
        </tr>
      </thead>
      <tbody>
        {approvals.map((a) => {
          const state = APPROVAL_TONE[approvalState(a, nowUnix)];
          return (
            <tr key={a.approvalId}>
              <td className="rai-mono">{a.toolName}</td>
              <td>
                <Badge tone={state.tone} dot>
                  {state.label}
                </Badge>
              </td>
              <td className="rai-mono">v{a.resourceVersion}</td>
              <td className="rai-mono">{formatExpiry(a.expiresAtUnix, nowUnix)}</td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

interface MintResult {
  approvalId: string;
  verified: boolean;
}

export function ApprovalDrawer({
  api,
  servers,
  onDone,
  onClose,
}: {
  api: RantaiApi;
  servers: readonly McpServerDto[];
  onDone: () => void;
  onClose: () => void;
}) {
  const options = servers.flatMap((s) => s.tools.map((t) => ({ server: s, tool: t })));
  const [pick, setPick] = useState(0);
  const [args, setArgs] = useState('{"query": "Q3 invoices"}');
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<MintResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const chosen = options[pick];
  const parsed = parseArgs(args);

  const submit = async () => {
    if (!chosen || !parsed.ok) return;
    setBusy(true);
    try {
      const out = await mintAndVerify(api, {
        ...chosen,
        args: parsed.value,
        verifyArgs: parsed.value,
        ttlSeconds: 120,
      });
      setResult(out);
      setError(null);
      onDone();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <aside className="tl-drawer" aria-label="Approve a tool call">
      <header className="tl-drawer__head">
        <span className="tl-drawer__title">Approve a tool call</span>
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          aria-label="Close"
          icon={<Icon name="x" size={14} />}
          onClick={onClose}
        />
      </header>
      {options.length === 0 ? (
        <p className="tl-note">Connect a server with a pinned tool first.</p>
      ) : (
        <form
          className="tl-form"
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          <label className="field">
            <span className="field__label">Tool</span>
            <select
              className="field__input"
              value={pick}
              onChange={(e) => setPick(Number(e.target.value))}
            >
              {options.map((o, i) => (
                <option key={o.tool.id} value={i}>
                  {o.server.name} · {o.tool.toolName}
                </option>
              ))}
            </select>
          </label>
          <label className="field">
            <span className="field__label">Arguments (JSON)</span>
            <textarea
              className="field__area rai-mono"
              rows={4}
              value={args}
              onChange={(e) => setArgs(e.target.value)}
            />
          </label>
          {parsed.ok ? null : <p className="tl-error">Arguments must be valid JSON.</p>}
          <div className="tl-form__actions">
            <Button type="submit" size="sm" variant="primary" disabled={busy || !parsed.ok}>
              {busy ? "Approving…" : "Approve"}
            </Button>
          </div>
        </form>
      )}
      {result ? (
        <output className="tl-result">
          <Badge tone={result.verified ? "success" : "danger"} dot>
            {result.verified ? "Verified" : "Rejected"}
          </Badge>
          <span className="rai-mono">{result.approvalId}</span>
        </output>
      ) : null}
      {error ? (
        <p className="tl-error" role="alert">
          {error}
        </p>
      ) : null}
    </aside>
  );
}

/** Durable approval requests inbox + decision history + single-use token audit log. */
export function ApprovalsPanel({ api }: { api: RantaiApi }) {
  const [requests, reloadRequests] = useResource(() => api.listMcpRequests(), api);
  const [approvals, reloadApprovals] = useResource(() => api.listMcpApprovals(), api);
  const [servers] = useResource(() => api.listMcpServers(), api);
  const [drawer, setDrawer] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [now, setNow] = useState(() => Math.floor(Date.now() / 1000));

  useEffect(() => {
    const t = setInterval(() => setNow(Math.floor(Date.now() / 1000)), 15_000);
    return () => clearInterval(t);
  }, []);

  const allRequests = requests.kind === "ready" ? requests.data.data : [];
  const pending = allRequests.filter((r) => r.decision === "pending");
  const history = allRequests.filter((r) => r.decision !== "pending");

  const decide = async (req: McpInvocationDto, decision: "approved" | "denied") => {
    setBusyId(req.id);
    setError(null);
    try {
      await api.decideMcpRequest(req.id, {
        decision,
        expectedRevision: req.securityRevision,
      });
      reloadRequests();
      reloadApprovals();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusyId(null);
    }
  };

  return (
    <section className="tl-section" aria-label="Approvals">
      <div className="tl-section__head">
        <span className="tl-eyebrow">Pending approval requests</span>
        <Button size="sm" variant="ghost" onClick={reloadRequests}>
          Refresh
        </Button>
      </div>
      {error ? (
        <p className="tl-error" role="alert">
          {error}
        </p>
      ) : null}
      {requests.kind === "loading" ? <p className="tl-note">Loading pending requests…</p> : null}
      {requests.kind === "error" ? <p className="tl-note">{failureCopy(requests.reason)}</p> : null}
      {requests.kind === "ready" ? (
        <PendingInvocationList
          requests={pending}
          busyId={busyId}
          onDecide={(req, d) => void decide(req, d)}
        />
      ) : null}

      {history.length > 0 ? (
        <>
          <div className="tl-section__head">
            <span className="tl-eyebrow">Recent decisions</span>
          </div>
          <InvocationHistoryRows requests={history} />
        </>
      ) : null}

      <div className="tl-section__head">
        <span className="tl-eyebrow">Single-use approvals</span>
        <Button
          size="sm"
          variant="secondary"
          icon={<Icon name="key" size={14} />}
          onClick={() => setDrawer(true)}
        >
          New approval
        </Button>
      </div>
      {approvals.kind === "loading" ? <p className="tl-note">Loading approvals…</p> : null}
      {approvals.kind === "error" ? (
        <p className="tl-note">{failureCopy(approvals.reason)}</p>
      ) : null}
      {approvals.kind === "ready" ? (
        <ApprovalRows approvals={approvals.data.data} nowUnix={now} />
      ) : null}
      {drawer ? (
        <ApprovalDrawer
          api={api}
          servers={servers.kind === "ready" ? servers.data.data : []}
          onDone={() => {
            setNow(Math.floor(Date.now() / 1000));
            reloadApprovals();
          }}
          onClose={() => setDrawer(false)}
        />
      ) : null}
    </section>
  );
}
