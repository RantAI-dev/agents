import type { McpApprovalDto, McpServerDto } from "@rantai/api-client";
import { Badge, Button, Icon } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureCopy, failureOf, useResource } from "../../lib/resource";
import { APPROVAL_TONE, approvalState, formatExpiry, mintAndVerify, parseArgs } from "./tools";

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

function MintDrawer({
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
  const [tamper, setTamper] = useState(false);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<MintResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const chosen = options[pick];
  const parsed = parseArgs(args);

  const submit = async () => {
    if (!chosen || !parsed.ok) return;
    setBusy(true);
    try {
      const verifyArgs = tamper ? { tampered: true } : parsed.value;
      const out = await mintAndVerify(api, {
        ...chosen,
        args: parsed.value,
        verifyArgs,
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
    <aside className="tl-drawer" aria-label="Mint and verify approval">
      <header className="tl-drawer__head">
        <span className="tl-drawer__title">Mint &amp; verify approval</span>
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
          <label className="tl-check">
            <input type="checkbox" checked={tamper} onChange={(e) => setTamper(e.target.checked)} />
            Verify with different arguments (should fail)
          </label>
          <div className="tl-form__actions">
            <Button type="submit" size="sm" variant="primary" disabled={busy || !parsed.ok}>
              {busy ? "Verifying…" : "Mint & verify"}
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

/** The caller's single-use approvals, plus a drawer that mints and verifies one live. */
export function ApprovalsPanel({ api }: { api: RantaiApi }) {
  const [approvals, reload] = useResource(() => api.listMcpApprovals(), api);
  const [servers] = useResource(() => api.listMcpServers(), api);
  const [drawer, setDrawer] = useState(false);
  const [now, setNow] = useState(() => Math.floor(Date.now() / 1000));

  useEffect(() => {
    const t = setInterval(() => setNow(Math.floor(Date.now() / 1000)), 15_000);
    return () => clearInterval(t);
  }, []);

  return (
    <section className="tl-section" aria-label="Approvals">
      <div className="tl-section__head">
        <span className="tl-eyebrow">Single-use approvals</span>
        <Button
          size="sm"
          variant="secondary"
          icon={<Icon name="key" size={14} />}
          onClick={() => setDrawer(true)}
        >
          Mint &amp; verify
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
        <MintDrawer
          api={api}
          servers={servers.kind === "ready" ? servers.data.data : []}
          onDone={() => {
            setNow(Math.floor(Date.now() / 1000));
            reload();
          }}
          onClose={() => setDrawer(false)}
        />
      ) : null}
    </section>
  );
}
