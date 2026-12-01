import { Button, Segmented } from "@rantai/ui";
import { useState } from "react";
import type { Edition, RantaiApi } from "../../../lib/api";
import { failureCopy, failureOf, useResource } from "../../../lib/resource";
import { downloadText } from "../../knowledge/CitationViewer";
import { LiveNote, Meter, Row, Section } from "../Row";
import { creditBreakdown } from "../billing";
import { dailyUsageBars, formatCount, modelShares, usageKpis } from "../usage";

const WINDOW_OPTIONS = [
  { value: "7", label: "7d" },
  { value: "30", label: "30d" },
  { value: "90", label: "90d" },
] as const;

const SCOPE_OPTIONS = [
  { value: "workspace", label: "Workspace" },
  { value: "me", label: "My usage" },
] as const;

export function UsagePane({
  api,
  edition = "cloud",
}: {
  api: RantaiApi;
  edition?: Edition | null;
}) {
  const [windowDays, setWindowDays] = useState<"7" | "30" | "90">("30");
  const [scope, setScope] = useState<"workspace" | "me">("workspace");
  const [exporting, setExporting] = useState(false);
  const [exportError, setExportError] = useState<string | null>(null);

  const daysNum = Number(windowDays);
  const [summary] = useResource(
    () => api.getUsageSummary({ days: daysNum, scope }),
    `${daysNum}:${scope}`,
  );
  const showCredits = edition !== "onprem";
  const [credits] = useResource(
    () => (showCredits ? api.getBillingCredits() : Promise.resolve(null)),
    `${edition ?? "unknown"}`,
  );
  const live =
    showCredits && credits.kind === "ready" && credits.data ? creditBreakdown(credits.data) : null;
  const usage = summary.kind === "ready" ? summary.data : null;
  const days = usage ? dailyUsageBars(usage) : [];
  const shares = usage ? modelShares(usage) : [];
  const activeDays = days.filter((d) => d.tokens > 0).length;

  const handleExportCsv = () => {
    setExporting(true);
    setExportError(null);
    api
      .exportUsageCsv({ days: daysNum, scope })
      .then((csv) => downloadText(`rantai-usage-${scope}-${daysNum}d.csv`, csv))
      .catch((err) => setExportError(failureOf(err).message))
      .finally(() => setExporting(false));
  };

  return (
    <>
      <Section
        title={`${scope === "me" ? "My usage" : "Workspace"} · last ${usage?.windowDays ?? daysNum} days`}
      >
        <div className="s-form__actions">
          <Segmented
            label="Usage scope"
            value={scope}
            onChange={(v) => setScope(v)}
            options={SCOPE_OPTIONS}
          />
          <Segmented
            label="Usage window"
            value={windowDays}
            onChange={(v) => setWindowDays(v)}
            options={WINDOW_OPTIONS}
          />
          <Button size="sm" variant="secondary" disabled={exporting} onClick={handleExportCsv}>
            {exporting ? "Exporting…" : "Export CSV"}
          </Button>
        </div>
        {exportError ? <LiveNote tone="danger">{exportError}</LiveNote> : null}
        {usage ? (
          <div className="usage-kpis">
            {usageKpis(usage).map((k) => (
              <div key={k.label} className="usage-kpi">
                <span className="usage-kpi__label">{k.label}</span>
                <b className="usage-num">{k.value}</b>
              </div>
            ))}
          </div>
        ) : null}
        {summary.kind === "loading" ? <LiveNote>Loading usage…</LiveNote> : null}
        {summary.kind === "error" ? <LiveNote>{failureCopy(summary.reason)}</LiveNote> : null}
      </Section>

      {days.length > 0 ? (
        <Section
          title="Daily token activity"
          description={`${activeDays} active ${activeDays === 1 ? "day" : "days"} in this window`}
        >
          <div className="usage-chart" role="img" aria-label="Daily token usage chart">
            {days.map((d) => (
              <div
                key={d.day}
                className="usage-bar"
                title={`${d.label}: ${formatCount(d.tokens)} tokens · ${formatCount(d.requests)} req · ${d.cost}`}
              >
                <span className="usage-bar__fill" style={{ height: `${d.heightPct}%` }} />
              </div>
            ))}
          </div>
          <div className="usage-chart__axis">
            <span>{days[0]?.label}</span>
            <span>{days[days.length - 1]?.label}</span>
          </div>
        </Section>
      ) : null}

      {showCredits ? (
        <Section>
          <Row
            label="Workspace credits"
            description={live ? live.detail : "Credits for hosted frontier models"}
          >
            <span className="usage-num">{live ? live.total : "—"}</span>
          </Row>
          {credits.kind === "loading" ? <LiveNote>Loading credits…</LiveNote> : null}
          {credits.kind === "error" ? <LiveNote>{failureCopy(credits.reason)}</LiveNote> : null}
        </Section>
      ) : null}

      <Section title="By model">
        {usage && shares.length === 0 ? <LiveNote>No usage in this window yet.</LiveNote> : null}
        <div className="usage-list">
          {shares.map((m) => (
            <div key={m.model} className="usage-item">
              <div className="usage-item__head">
                <span>{m.label}</span>
                <span className="usage-item__meta">
                  {formatCount(m.requests)} req · {formatCount(m.tokens)} tokens · {m.cost}
                </span>
                <span>{m.percent}%</span>
              </div>
              <Meter percent={m.percent} label={`${m.label} share of tokens`} />
            </div>
          ))}
        </div>
      </Section>
    </>
  );
}
