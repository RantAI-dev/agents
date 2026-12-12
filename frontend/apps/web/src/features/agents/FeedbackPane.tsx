import type { AgentAnalyticsDto, AgentFeedbackDto, RantaiApi } from "@rantai/api-client";
import { Button, EmptyState, Icon, SelectMenu } from "@rantai/ui";
import { useState } from "react";
import { failureCopy, useResource } from "../../lib/resource";
import { reasonLabel } from "../workspace/answerScores";
import { AnalyticsPane } from "./AnalyticsPane";
import "./feedback.css";

const PERIODS = [
  { value: "7", label: "Last 7 days" },
  { value: "30", label: "Last 30 days" },
  { value: "90", label: "Last 90 days" },
] as const;
type Period = (typeof PERIODS)[number]["value"];

export interface FeedbackPaneProps {
  api: RantaiApi;
  agentId: string;
  /** Publishing while this is open changes which version the counts call live. */
  liveVersionId: string | null;
  initialAnalytics?: AgentAnalyticsDto | undefined;
}

/** How people rated this agent's answers. Counts only: no chats, no names. */
export function FeedbackPane({ api, agentId, liveVersionId, initialAnalytics }: FeedbackPaneProps) {
  const [period, setPeriod] = useState<Period>("30");
  const [usageOpen, setUsageOpen] = useState(false);

  return (
    <div className="ag-pane ag-fb">
      <header className="ag-fb__head">
        <h2>Feedback</h2>
        <SelectMenu
          className="ag-fb__period"
          value={period}
          options={PERIODS}
          onChange={setPeriod}
          ariaLabel="Period"
        />
      </header>
      {/* Keyed, so counts of another period or version never stand under this one. */}
      <FeedbackCounts
        key={`${agentId} ${period} ${liveVersionId}`}
        api={api}
        agentId={agentId}
        days={Number(period)}
      />
      <details
        className="ag-fb__usage"
        onToggle={(event) => setUsageOpen(event.currentTarget.open)}
      >
        <summary>
          Usage by version and tool
          <Icon name="chevron-right" size={14} />
        </summary>
        {usageOpen || initialAnalytics ? (
          <AnalyticsPane
            api={api}
            agentId={agentId}
            {...(initialAnalytics ? { initialAnalytics } : {})}
          />
        ) : null}
      </details>
    </div>
  );
}

function FeedbackCounts(props: { api: RantaiApi; agentId: string; days: number }) {
  const { api, agentId, days } = props;
  const [feedback, reload] = useResource(() => api.getAgentFeedback(agentId, days), api);
  if (feedback.kind === "loading") return <p className="ag-muted">Loading feedback…</p>;
  if (feedback.kind === "ready") return <FeedbackSummary data={feedback.data} />;
  return (
    <EmptyState
      icon="alert"
      title="Feedback didn't load"
      description={failureCopy(feedback.reason)}
      action={
        <Button size="sm" onClick={reload}>
          Try again
        </Button>
      }
    />
  );
}

export function FeedbackSummary({ data }: { data: AgentFeedbackDto }) {
  const total = data.helpful + data.notHelpful;
  if (total === 0) {
    return (
      <p className="ag-fb__none">
        No ratings in the last {data.days} days. People can mark an answer Helpful or Not helpful in
        chat.
      </p>
    );
  }
  return (
    <>
      <div className="ag-fb__score">
        <p>
          {data.helpful} of {total} rated {total === 1 ? "answer was" : "answers were"} helpful
        </p>
        <span>
          {Math.round((data.helpful / total) * 100)}% helpful. {data.notHelpful} not helpful.
        </span>
      </div>
      {data.reasons.length > 0 ? (
        <section>
          <h3>Reasons for not helpful</h3>
          <dl className="ag-fb__rows">
            {data.reasons.map((r) => (
              <div key={r.reason ?? "none"}>
                <dt>{reasonLabel(r.reason)}</dt>
                <dd>{r.count}</dd>
              </div>
            ))}
          </dl>
        </section>
      ) : null}
      <section>
        <h3>By version</h3>
        <dl className="ag-fb__rows">
          {data.byVersion.map((v) => (
            <div key={v.version}>
              <dt>
                v{v.version}
                {v.isLive ? ", live" : ""}
              </dt>
              <dd>
                {v.helpful} of {v.helpful + v.notHelpful} helpful
              </dd>
            </div>
          ))}
        </dl>
      </section>
    </>
  );
}
