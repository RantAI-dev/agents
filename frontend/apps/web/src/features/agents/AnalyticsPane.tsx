import type { AgentAnalyticsDto, RantaiApi } from "@rantai/api-client";
import { Badge, Button, EmptyState, Eyebrow, Icon } from "@rantai/ui";
import { useCallback, useEffect, useState } from "react";
import { type Resource, failureCopy, settle } from "../../lib/resource";
import "./agentEvals.css";

export interface AnalyticsPaneProps {
  api: RantaiApi;
  agentId: string;
  /** Preloaded analytics (tests); otherwise fetched on mount. */
  initialAnalytics?: AgentAnalyticsDto;
}

function fmtNum(n: number): string {
  return n.toLocaleString("en-US");
}

function fmtPct(rate: number): string {
  return `${(rate * 100).toFixed(1)}%`;
}

function kindTone(kind: string): "accent" | "warning" | "neutral" {
  if (kind === "mcp") return "warning";
  if (kind === "kb") return "accent";
  return "neutral";
}

/** Privacy-preserving per-agent & per-version analytics (zero prompt or response content). */
export function AnalyticsPane({ api, agentId, initialAnalytics }: AnalyticsPaneProps) {
  const [state, setState] = useState<Resource<AgentAnalyticsDto>>(
    initialAnalytics ? { kind: "ready", data: initialAnalytics } : { kind: "loading" },
  );
  const [refreshing, setRefreshing] = useState(false);

  const load = useCallback(
    async (spinner: boolean) => {
      if (spinner) setRefreshing(true);
      const res = await settle(() => api.getAgentAnalytics(agentId));
      setState(res);
      if (spinner) setRefreshing(false);
    },
    [api, agentId],
  );

  useEffect(() => {
    if (initialAnalytics) return;
    let active = true;
    setState({ kind: "loading" });
    void settle(() => api.getAgentAnalytics(agentId)).then((res) => {
      if (active) setState(res);
    });
    return () => {
      active = false;
    };
  }, [api, agentId, initialAnalytics]);

  if (state.kind === "loading") {
    return (
      <div className="ag-pane">
        <span className="ag-muted">Loading analytics…</span>
      </div>
    );
  }
  if (state.kind === "error") {
    return (
      <div className="ag-pane">
        <EmptyState
          icon="alert"
          title="Analytics didn't load"
          description={failureCopy(state.reason)}
        />
      </div>
    );
  }

  const data = state.data;
  const totalTokens = data.inputTokens + data.outputTokens;

  return (
    <div className="ag-pane">
      <div className="ag-gate">
        <div className="ag-gate__copy">
          <Icon name="pulse" size={14} />
          <p className="ag-privacy-note">
            Aggregated run, token, and tool metrics only — user prompts and replies are never stored
            here.
          </p>
        </div>
        <Button size="sm" variant="ghost" disabled={refreshing} onClick={() => void load(true)}>
          {refreshing ? "Refreshing…" : "Refresh"}
        </Button>
      </div>

      <div className="ag-kpi-grid" aria-label="Agent analytics summary">
        <div className="ag-kpi">
          <span className="ag-kpi__label">Total runs</span>
          <span className="ag-kpi__val">{fmtNum(data.totalRuns)}</span>
          <span className="ag-kpi__sub">{fmtNum(data.failedRuns)} failed</span>
        </div>
        <div className="ag-kpi">
          <span className="ag-kpi__label">Failure rate</span>
          <span className="ag-kpi__val">{fmtPct(data.failureRate)}</span>
          <span className="ag-kpi__sub">
            {data.totalRuns === 0 ? "No runs yet" : "Across all versions"}
          </span>
        </div>
        <div className="ag-kpi">
          <span className="ag-kpi__label">Tokens</span>
          <span className="ag-kpi__val">{fmtNum(totalTokens)}</span>
          <span className="ag-kpi__sub">
            {fmtNum(data.inputTokens)} in · {fmtNum(data.outputTokens)} out
          </span>
        </div>
        <div className="ag-kpi">
          <span className="ag-kpi__label">Tool calls</span>
          <span className="ag-kpi__val">{fmtNum(data.totalToolCalls)}</span>
          <span className="ag-kpi__sub">
            avg {fmtNum(data.avgToolLatencyMs)}ms · {fmtNum(data.failedToolCalls)} err
          </span>
        </div>
      </div>

      {data.totalRuns === 0 && data.totalToolCalls === 0 ? (
        <EmptyState
          icon="pulse"
          title="No usage recorded yet"
          description="Chat runs with this published agent appear here grouped by version and tool."
        />
      ) : (
        <>
          {data.byVersion.length > 0 ? (
            <>
              <Eyebrow count={data.byVersion.length}>By version</Eyebrow>
              <div className="ag-table-wrap">
                <table className="ag-table" aria-label="Analytics by version">
                  <thead>
                    <tr>
                      <th>Version</th>
                      <th className="is-num">Runs</th>
                      <th className="is-num">Failed</th>
                      <th className="is-num">Tokens (in / out)</th>
                      <th className="is-num">Tool calls</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.byVersion.map((v) => (
                      <tr key={v.agentVersionId ?? "unversioned"}>
                        <td className="ag-mono">
                          {v.version !== null && v.version !== undefined ? `v${v.version}` : "—"}
                        </td>
                        <td className="is-num">{fmtNum(v.runs)}</td>
                        <td className="is-num">{fmtNum(v.failedRuns)}</td>
                        <td className="is-num">
                          {fmtNum(v.inputTokens)} / {fmtNum(v.outputTokens)}
                        </td>
                        <td className="is-num">{fmtNum(v.toolCalls)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </>
          ) : null}

          {data.byTool.length > 0 ? (
            <>
              <Eyebrow count={data.byTool.length}>By tool</Eyebrow>
              <div className="ag-table-wrap">
                <table className="ag-table" aria-label="Analytics by tool">
                  <thead>
                    <tr>
                      <th>Kind</th>
                      <th>Tool</th>
                      <th className="is-num">Calls</th>
                      <th className="is-num">Failed</th>
                      <th className="is-num">Approvals</th>
                      <th className="is-num">Avg latency</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.byTool.map((t) => (
                      <tr key={`${t.toolKind}:${t.nameHidden}:${t.toolName}`}>
                        <td>
                          <Badge tone={kindTone(t.toolKind)}>{t.toolKind}</Badge>
                        </td>
                        {t.nameHidden ? (
                          <td className="ag-muted">Tools you can&apos;t see</td>
                        ) : (
                          <td className="ag-mono">{t.toolName}</td>
                        )}
                        <td className="is-num">{fmtNum(t.calls)}</td>
                        <td className="is-num">{fmtNum(t.failedCalls)}</td>
                        <td className="is-num">{fmtNum(t.approvalRequests)}</td>
                        <td className="is-num">{fmtNum(t.avgLatencyMs)}ms</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </>
          ) : null}
        </>
      )}
    </div>
  );
}
