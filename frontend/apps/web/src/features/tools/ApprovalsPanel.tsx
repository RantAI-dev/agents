import type { McpApprovalDto, McpInvocationDto, McpServerDto } from "@rantai/api-client";
import { Badge, Button, EmptyState, Icon, Modal, SelectMenu } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { type Resource, failureCopy, failureOf, useResource } from "../../lib/resource";
import { SchemaForm } from "./SchemaForm";
import {
  APPROVAL_TONE,
  approvalState,
  formatExpiry,
  formatLocalTime,
  humanizeEnum,
  mintAndVerify,
  parseArgs,
} from "./tools";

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

function formatPreviewValue(val: unknown): string {
  if (val === null || val === undefined) return "—";
  if (typeof val === "string") return val;
  if (typeof val === "number" || typeof val === "boolean") return String(val);
  return JSON.stringify(val);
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
    return (
      <EmptyState
        icon="check"
        title="No pending approval requests"
        description="When an agent or pipeline pauses for human review before running a write tool, it appears here."
      />
    );
  }
  return (
    <ul className="tl-cards">
      {requests.map((req) => {
        const busy = busyId === req.id;
        const previewObj =
          req.argsPreview && typeof req.argsPreview === "object" && !Array.isArray(req.argsPreview)
            ? (req.argsPreview as Record<string, unknown>)
            : null;
        // Sent as null when a pipeline built them from a source this person has lost since.
        const isWithheld = req.argsPreview === null;
        const entries = previewObj ? Object.entries(previewObj) : [];
        return (
          <li key={req.id} className="tl-card">
            <div className="tl-card__head">
              <div className="tl-card__id">
                <span className="tl-tile" aria-hidden="true">
                  <Icon name="lock" size={15} />
                </span>
                <div className="tl-card__meta">
                  <span className="tl-card__name">
                    {req.serverName} · <span className="rai-mono">{req.toolName}</span>
                  </span>
                  <span className="tl-card__sub">
                    {humanizeEnum(req.originKind)} · Rev {req.securityRevision} · Expires{" "}
                    {formatLocalTime(req.expiresAt)}
                  </span>
                </div>
              </div>
              <div className="tl-card__actions">
                <Badge tone="warning" dot>
                  Pending
                </Badge>
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={busy}
                  aria-label={`Deny ${req.toolName} on ${req.serverName}`}
                  onClick={() => onDecide(req, "denied")}
                >
                  Deny
                </Button>
                <Button
                  size="sm"
                  variant="primary"
                  disabled={busy || isWithheld}
                  aria-label={`Approve ${req.toolName} on ${req.serverName}`}
                  onClick={() => onDecide(req, "approved")}
                >
                  {busy ? "Saving…" : "Approve"}
                </Button>
              </div>
            </div>
            {entries.length > 0 ? (
              <dl className="tl-kv">
                {entries.map(([k, v]) => (
                  <div key={k} style={{ display: "contents" }}>
                    <dt>{k}</dt>
                    <dd>{formatPreviewValue(v)}</dd>
                  </div>
                ))}
              </dl>
            ) : (
              <p className="tl-note">
                {isWithheld
                  ? "Arguments withheld: they use a source you can no longer read. Start the pipeline again."
                  : "No arguments supplied."}
              </p>
            )}
            <details className="tl-disclosure">
              <summary>Raw JSON arguments</summary>
              <div className="tl-disclosure__body">
                <pre className="tl-pre rai-mono">
                  {JSON.stringify(req.argsPreview ?? {}, null, 2)}
                </pre>
              </div>
            </details>
          </li>
        );
      })}
    </ul>
  );
}

export function InvocationHistoryRows({ requests }: { requests: readonly McpInvocationDto[] }) {
  if (requests.length === 0) return null;
  return (
    <div className="tl-table-wrap">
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
              <td>{humanizeEnum(r.originKind)}</td>
              <td>
                <Badge tone={decisionTone(r.decision)} dot>
                  {humanizeEnum(r.decision)}
                </Badge>
              </td>
              <td>{humanizeEnum(r.executionState)}</td>
              <td className="rai-mono">{formatLocalTime(r.createdAt)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function ApprovalRows({
  approvals,
  nowUnix,
}: {
  approvals: readonly McpApprovalDto[];
  nowUnix: number;
}) {
  if (approvals.length === 0) {
    return (
      <EmptyState
        icon="key"
        title="No single-use approvals"
        description="Pre-authorized single-use tokens appear here with their schema pin and expiry."
      />
    );
  }
  return (
    <div className="tl-table-wrap">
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
    </div>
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
  const options = servers.flatMap((s) =>
    s.tools.map((t) => ({
      value: `${s.id}:${t.id}`,
      label: `${s.name} · ${t.toolName}`,
      server: s,
      tool: t,
    })),
  );
  const [selectedValue, setSelectedValue] = useState(options[0]?.value ?? "");
  const [argsText, setArgsText] = useState("{}");
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<MintResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const chosen = options.find((o) => o.value === selectedValue) ?? options[0];
  const parsedArgs = parseArgs(argsText);

  const submit = async () => {
    if (!chosen || !parsedArgs.ok) return;
    setBusy(true);
    try {
      const out = await mintAndVerify(api, {
        server: chosen.server,
        tool: chosen.tool,
        args: parsedArgs.value,
        verifyArgs: parsedArgs.value,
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
    <Modal open onClose={onClose} title="Approve a tool call">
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
          <div className="cmodal__field">
            <span>Tool</span>
            <SelectMenu
              ariaLabel="Tool"
              value={chosen?.value ?? ""}
              options={options.map((o) => ({ value: o.value, label: o.label }))}
              onChange={(val) => {
                setSelectedValue(val);
                setArgsText("{}");
              }}
            />
          </div>
          <SchemaForm
            key={chosen?.value ?? "none"}
            schema={chosen?.tool.inputSchema}
            valueText={argsText}
            onChangeText={setArgsText}
            label="Arguments"
            readOnly={busy}
          />
          <div className="tl-form__actions">
            <Button size="sm" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" size="sm" variant="primary" disabled={busy || !parsedArgs.ok}>
              {busy ? "Approving…" : "Approve"}
            </Button>
          </div>
        </form>
      )}
      {result ? (
        <output className="tl-banner tl-banner--ok" aria-live="polite">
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
    </Modal>
  );
}

/** Durable approval requests inbox + decision history + single-use token audit log. */
export function ApprovalsPanel({
  api,
  sharedServers,
  sharedRequests,
  onRequestsChanged,
}: {
  api: RantaiApi;
  sharedServers?: readonly McpServerDto[];
  sharedRequests?: Resource<{ data: McpInvocationDto[] }>;
  onRequestsChanged?: () => void;
}) {
  const [localRequests, reloadLocalRequests] = useResource(
    (skip: boolean) =>
      skip ? Promise.resolve({ data: [] as McpInvocationDto[] }) : api.listMcpRequests(),
    Boolean(sharedRequests),
  );
  const requests = sharedRequests ?? localRequests;
  const reloadRequests = onRequestsChanged ?? reloadLocalRequests;

  const [approvals, reloadApprovals] = useResource(() => api.listMcpApprovals(), api);
  const [localServers] = useResource(
    (skip: boolean) =>
      skip ? Promise.resolve({ data: [] as McpServerDto[] }) : api.listMcpServers(),
    Boolean(sharedServers),
  );
  const servers = sharedServers ?? (localServers.kind === "ready" ? localServers.data.data : []);

  const [drawer, setDrawer] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [now, setNow] = useState(() => Math.floor(Date.now() / 1000));

  const approvalList = approvals.kind === "ready" ? approvals.data.data : [];
  const hasActiveApprovals = approvalList.some((a) => approvalState(a, now) === "active");

  useEffect(() => {
    if (!hasActiveApprovals || typeof document === "undefined") return;
    const tick = () => {
      if (!document.hidden) setNow(Math.floor(Date.now() / 1000));
    };
    const timer = setInterval(tick, 15_000);
    document.addEventListener("visibilitychange", tick);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", tick);
    };
  }, [hasActiveApprovals]);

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
        <h2 className="tl-heading">Pending approval requests ({pending.length})</h2>
        <Button size="sm" variant="ghost" onClick={reloadRequests}>
          Refresh
        </Button>
      </div>
      {error ? (
        <p className="tl-error" role="alert">
          {error}
        </p>
      ) : null}
      {requests.kind === "loading" ? (
        <div className="tl-skel" aria-busy="true" aria-label="Loading pending approval requests" />
      ) : null}
      {requests.kind === "error" ? (
        <div className="tl-banner tl-banner--err" role="alert">
          <span>{failureCopy(requests.reason)}</span>
          <Button size="sm" variant="ghost" onClick={reloadRequests}>
            Retry
          </Button>
        </div>
      ) : null}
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
            <h2 className="tl-heading">Recent decisions</h2>
          </div>
          <InvocationHistoryRows requests={history} />
        </>
      ) : null}

      <div className="tl-section__head">
        <h2 className="tl-heading">Single-use approvals</h2>
        <Button
          size="sm"
          variant="secondary"
          icon={<Icon name="key" size={14} />}
          onClick={() => setDrawer(true)}
        >
          New approval
        </Button>
      </div>
      {approvals.kind === "loading" ? (
        <div className="tl-skel" aria-busy="true" aria-label="Loading approvals" />
      ) : null}
      {approvals.kind === "error" ? (
        <div className="tl-banner tl-banner--err" role="alert">
          <span>{failureCopy(approvals.reason)}</span>
          <Button size="sm" variant="ghost" onClick={reloadApprovals}>
            Retry
          </Button>
        </div>
      ) : null}
      {approvals.kind === "ready" ? <ApprovalRows approvals={approvalList} nowUnix={now} /> : null}
      {drawer ? (
        <ApprovalDrawer
          api={api}
          servers={servers}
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
