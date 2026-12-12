import type { AiPolicyDto, RoutingTestCase, RoutingTestRun } from "@rantai/api-client";
import { Button, Card, Icon, SelectMenu } from "@rantai/ui";
import { useEffect, useMemo, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureCopy, useResource } from "../../../lib/resource";
import { loadAgents } from "../../agents/agentsApi";
import { ENGINE_LABEL, type EngineChoice, engineOf } from "../routing";
import { choiceOf, defaultAgentOf, expectedChoices, isActive } from "../routingTests";
import { loadSuite, testFailure } from "../routingTestsApi";
import { Skeleton } from "./LiveState";
import { RoutingExamplesList } from "./RoutingExamplesList";
import { RoutingFix } from "./RoutingFix";
import { RoutingRunSummary } from "./RoutingRunSummary";
import { RoutingTestsAdd } from "./RoutingTestsAdd";
import { RoutingTestsList } from "./RoutingTestsList";
import { RoutingTry } from "./RoutingTry";
import "../routingTests.css";

const POLL_MS = 1500;

/** Admin → AI policy → Routing: try a message, keep it as a test, and see how often Auto is right. */
export function RoutingTestsCard({ api, dto }: { api: RantaiApi; dto: AiPolicyDto }) {
  const [suite, reload] = useResource(() => loadSuite(api), null);
  const [agents, reloadAgents] = useResource(() => loadAgents(api), null);
  const [choice, setChoice] = useState<EngineChoice>("automatic");
  const [live, setLive] = useState<RoutingTestRun | null>(null);
  const [busy, setBusy] = useState(false);
  const [adding, setAdding] = useState(false);
  const [fixing, setFixing] = useState<RoutingTestCase | null>(null);
  const [error, setError] = useState<string | null>(null);

  const runs = suite.kind === "ready" ? suite.data.runs : [];
  const found = isActive(live ?? undefined) ? live : runs.find(isActive);
  // A list loaded before the run finished must not bring a finished run back to life.
  const active = found && !(live?.id === found.id && !isActive(live)) ? found : null;
  const activeId = active?.id ?? null;

  useEffect(() => {
    if (!activeId) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const next = await api.getRoutingRun(activeId);
        if (stopped) return;
        setLive(next);
        if (!isActive(next)) {
          reload();
          return;
        }
      } catch {
        // A missed poll is harmless: the run goes on and the next one catches up.
      }
      if (!stopped) timer = setTimeout(() => void poll(), POLL_MS);
    };
    timer = setTimeout(() => void poll(), POLL_MS);
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [api, activeId, reload]);

  const agentList = agents.kind === "ready" ? agents.data : null;
  const configured = dto.policy.routing.defaultAgentId ?? null;
  const fallback = useMemo(
    () => defaultAgentOf(agentList ?? [], configured),
    [agentList, configured],
  );
  const choices = useMemo(() => expectedChoices(agentList ?? [], fallback), [agentList, fallback]);
  const engine = engineOf(choice);

  const act = async (work: () => Promise<RoutingTestRun>) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      setLive(await work());
    } catch (err) {
      setError(testFailure(err));
    } finally {
      setBusy(false);
      reload();
    }
  };

  const failed = suite.kind === "error" ? suite : agents.kind === "error" ? agents : null;
  const cases: RoutingTestCase[] = suite.kind === "ready" ? suite.data.cases : [];
  const examples = suite.kind === "ready" ? suite.data.examples : [];
  return (
    <Card
      headingLevel="h2"
      title="Test routing"
      description="See which agent Auto picks for a new chat. Tests use the agents you can use."
      actions={
        dto.capabilities.decisionModel ? (
          <SelectMenu<EngineChoice>
            ariaLabel="Router to test with"
            className="rt-router"
            variant="inline"
            align="end"
            value={choice}
            options={[
              {
                value: "automatic",
                label: "Current router",
                hint: ENGINE_LABEL[dto.effectiveEngine],
              },
              { value: "llm", label: ENGINE_LABEL.llm },
              { value: "decision_model", label: ENGINE_LABEL.decision_model },
            ]}
            onChange={setChoice}
          />
        ) : undefined
      }
    >
      {failed ? (
        <div className="adm-alert" role="alert">
          <span>{failureCopy(failed.reason)}</span>
          <Button
            size="sm"
            variant="ghost"
            onClick={() => {
              reload();
              reloadAgents();
            }}
          >
            Retry
          </Button>
        </div>
      ) : suite.kind === "loading" || !agentList ? (
        <Skeleton what="routing tests" />
      ) : (
        <>
          <RoutingTry
            api={api}
            engine={engine}
            fallback={fallback}
            choices={choices}
            onSaved={reload}
            onFix={setFixing}
          />
          <section className="aip-sub" aria-label="Saved tests">
            <div className="aip-sub__head">
              <h3 className="aip-sub__title">Saved tests</h3>
              <div className="aip-sub__actions">
                <Button
                  size="sm"
                  variant="ghost"
                  icon={<Icon name="plus" size={13} />}
                  onClick={() => setAdding(true)}
                >
                  Add several
                </Button>
                {cases.length > 0 && !active ? (
                  <Button
                    size="sm"
                    disabled={busy}
                    icon={<Icon name="zap" size={13} />}
                    onClick={() => void act(() => api.startRoutingRun(engine ? { engine } : {}))}
                  >
                    {busy ? "Starting…" : "Run tests"}
                  </Button>
                ) : null}
              </div>
            </div>
            {error ? (
              <p className="rt-note is-bad" role="alert">
                {error}
              </p>
            ) : null}
            {cases.length === 0 ? (
              <p className="aip-empty">
                Try a message above and save it. A few for each agent show which ones Auto mixes up.
              </p>
            ) : (
              <>
                <RoutingRunSummary
                  runs={runs}
                  active={active}
                  cases={cases}
                  fallback={fallback}
                  cancelling={busy}
                  onCancel={(run) => void act(() => api.cancelRoutingRun(run.id))}
                />
                <RoutingTestsList
                  api={api}
                  cases={cases}
                  fallback={fallback}
                  choices={choices}
                  onChanged={reload}
                  onFix={setFixing}
                />
              </>
            )}
          </section>
          <RoutingExamplesList api={api} examples={examples} onChanged={reload} />
          {fixing ? (
            <RoutingFix
              key={fixing.id}
              api={api}
              test={fixing}
              engine={engine}
              agentName={choices.find((c) => c.value === choiceOf(fixing.expected))?.label ?? ""}
              fallback={fallback}
              cases={cases}
              onClose={() => setFixing(null)}
              onAdded={reload}
            />
          ) : null}
          <RoutingTestsAdd
            api={api}
            open={adding}
            choices={choices}
            onClose={() => setAdding(false)}
            onSaved={reload}
          />
        </>
      )}
    </Card>
  );
}
