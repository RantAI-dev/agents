import type {
  AgentAnalyticsDto,
  AgentDto,
  AgentEvalsResponse,
  AgentMcpProfileDto,
  AgentVersionDto,
  PipelineDto,
  RantaiApi,
} from "@rantai/api-client";
import { Button, PixelAgentTile, cx } from "@rantai/ui";
import { useCallback, useEffect, useRef, useState } from "react";
import { PhotoField } from "../../components/PhotoField";
import { base64Of } from "../../lib/photo";
import { failureOf } from "../../lib/resource";
import { AccessPane } from "./AccessPane";
import { AgentMcpProfilesPane } from "./AgentMcpProfilesPane";
import { type AgentOpening, Crumb } from "./AgentStart";
import { BuildPanel } from "./BuildPanel";
import {
  type AttachedServers,
  DraftOverview,
  type EditorSection,
  SectionPanel,
} from "./DraftPanel";
import { AnswersPane, BasicsPane, KnowledgePane, RoutingPane, ToolsPane } from "./EditorPanes";
import { EvalsPane } from "./EvalsPane";
import { FeedbackPane } from "./FeedbackPane";
import { HistoryPane } from "./HistoryPane";
import { InstructionsField } from "./InstructionsField";
import { MoreMenu } from "./MoreMenu";
import { OpeningQuestionsField } from "./OpeningQuestionsField";
import { PipelinePane } from "./PipelinePane";
import { ConflictBanner, PublishButton, PublishStatus, publishNote } from "./PublishControls";
import { TalkTabs, type TalkView, useOneColumn } from "./TalkTabs";
import { TestPanel } from "./TestPanel";
import { WorkspaceExamples } from "./WorkspaceExamples";
import { agentActions } from "./agentActions";
import {
  type AgentDraft,
  draftFromAgent,
  isBuiltInDefaultAgent,
  isDirty,
  publishState,
  withoutServerTools,
} from "./agentDraft";
import {
  type AccessData,
  type EditorSources,
  isDraftConflict,
  loadEditorSources,
  saveAgentDraft,
} from "./agentsApi";
import { agentGlyph, mergeDraft } from "./aiDraft";
import { isActiveRun, evalGateBlocked as isEvalGateBlocked, publishCheckCopy } from "./evalModel";
import "./agentWork.css";

export interface AgentEditorViewProps {
  api: RantaiApi;
  agent: AgentDto;
  onBack: () => void;
  onSaved: (agent: AgentDto) => void;
  onDelete: (agent: AgentDto) => Promise<void>;
  initialSection?: EditorSection;
  /** The request a new agent was made from; the conversation goes on under it. */
  initialLog?: AgentOpening["log"] | undefined;
  /** Preloaded knowledge and tools (tests); otherwise fetched on mount. */
  initialSources?: EditorSources;
  /** Preloaded grants and pipelines (tests); otherwise each pane fetches its own. */
  initialAccess?: AccessData;
  initialPipelines?: PipelineDto[];
  initialVersions?: AgentVersionDto[];
  initialEvals?: AgentEvalsResponse;
  initialAnalytics?: AgentAnalyticsDto;
  /** Starts with the draft-conflict banner shown (tests). */
  initialConflict?: boolean;
}

const EVAL_POLL_MS = 2000;

export function AgentEditorView({
  api,
  agent: initialAgent,
  onBack,
  onSaved,
  onDelete,
  initialSection,
  initialLog,
  initialSources,
  initialAccess,
  initialPipelines,
  initialVersions,
  initialEvals,
  initialAnalytics,
  initialConflict = false,
}: AgentEditorViewProps) {
  const [agent, setAgent] = useState(initialAgent);
  const [draft, setDraft] = useState<AgentDraft>(() => draftFromAgent(initialAgent));
  const [talk, setTalk] = useState<"build" | "test">("build");
  const [section, setSection] = useState<EditorSection | null>(initialSection ?? null);
  // A phone shows the conversation or the draft; wider screens show both.
  const [draftUp, setDraftUp] = useState(initialSection !== undefined);
  const oneColumn = useOneColumn();
  const view: TalkView = oneColumn && draftUp ? "draft" : talk;
  const root = useRef<HTMLElement>(null);
  const instructions = useRef<HTMLHeadingElement>(null);
  // Counted when a rollback or reload replaces the draft, so nothing started before it lands after.
  const [generation, setGeneration] = useState(0);
  const replaced = useRef(0);
  const photoChanges = useRef(0);
  const [attached, setAttached] = useState<AttachedServers>();
  const [profileChanges, setProfileChanges] = useState(0);
  const [sources, setSources] = useState<EditorSources>(initialSources ?? { kbs: [], servers: [] });
  const [evals, setEvals] = useState<AgentEvalsResponse | null>(initialEvals ?? null);
  const [saving, setSaving] = useState<"draft" | "publish" | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [conflict, setConflict] = useState(initialConflict);
  const [reloading, setReloading] = useState(false);
  const dirty = isDirty(draft, agent);
  const status = publishState(agent, dirty);
  const builtIn = isBuiltInDefaultAgent(agent);
  const evalGateBlocked = isEvalGateBlocked(evals, dirty, agent.draftRevision);
  const runActive = isActiveRun(evals?.activeRun);

  useEffect(() => {
    if (initialSources) return;
    let active = true;
    void loadEditorSources(api).then((s) => {
      if (active) setSources(s);
    });
    return () => {
      active = false;
    };
  }, [api, initialSources]);

  const reloadEvals = useCallback(() => {
    void api
      .listAgentEvals(agent.id)
      .then(setEvals)
      .catch(() => undefined);
  }, [api, agent.id]);

  useEffect(() => {
    if (!initialEvals) reloadEvals();
  }, [initialEvals, reloadEvals]);

  // Lives here, not with the saved tests, so Publish unlocks even when the run ends while they are closed.
  useEffect(() => {
    if (!runActive) return;
    const timer = setInterval(reloadEvals, EVAL_POLL_MS);
    return () => clearInterval(timer);
  }, [runActive, reloadEvals]);

  // An attached server's tools are not in the draft, so the overview asks for them.
  const overview = section === null;
  // biome-ignore lint/correctness/useExhaustiveDependencies: `profileChanges` asks again.
  useEffect(() => {
    if (!overview) return;
    let active = true;
    api
      .listAgentMcpProfiles(agent.id)
      .then(({ data, hiddenCount }) => {
        if (!active) return;
        const on = data.filter((p) => p.isEnabled);
        setAttached({
          servers: on.map((p) => ({ id: p.serverId, name: p.serverName })),
          hidden: hiddenCount,
        });
      })
      .catch(() => {
        if (active) setAttached({ servers: [], hidden: 0, failed: true });
      });
    return () => {
      active = false;
    };
  }, [api, agent.id, overview, profileChanges]);

  /** Another version takes the draft's place: a rollback or a reload. */
  const replace = (next: AgentDto) => {
    replaced.current += 1;
    setGeneration(replaced.current);
    setAgent(next);
    setDraft(draftFromAgent(next));
    saved(next);
  };

  const saved = (next: AgentDto) => {
    // A save moves the draft revision, and the publish check is computed against it.
    reloadEvals();
    onSaved(next);
  };

  // Only the photo moves: adopting the whole reply would drop unsaved edits or hide a conflict.
  const showPhoto = (next: AgentDto) => {
    photoChanges.current += 1;
    setAgent((current) => ({ ...current, avatarUrl: next.avatarUrl ?? null }));
    setError(null);
    onSaved(next);
  };

  // The API dropped these from the saved draft; sending them again would switch them back on.
  const dropServerTools = (profile: AgentMcpProfileDto) => {
    setAgent((current) => ({ ...current, toolIds: withoutServerTools(current.toolIds, profile) }));
    setDraft((current) => ({ ...current, toolIds: withoutServerTools(current.toolIds, profile) }));
  };

  const save = (publish: boolean, changeSummary?: string, skipEvalGate = false) => {
    const [sent, before, photo] = [draft, replaced.current, photoChanges.current];
    setSaving(publish ? "publish" : "draft");
    setError(null);
    saveAgentDraft(api, agent.id, draft, publish, {
      expectedDraftRevision: agent.draftRevision,
      changeSummary,
      skipEvalGate,
    })
      .then((next) => {
        if (replaced.current !== before) return;
        setConflict(false);
        // What was typed, built or undone while this was saving is newer than the reply.
        setAgent((now) =>
          photoChanges.current === photo ? next : { ...next, avatarUrl: now.avatarUrl ?? null },
        );
        setDraft((now) => mergeDraft(sent, draftFromAgent(next), now));
        saved(next);
      })
      .catch((err) => {
        if (isDraftConflict(err)) {
          if (publish && evalGateBlocked && !skipEvalGate) {
            setError("Run and pass the saved tests for this draft first.");
          } else {
            setConflict(true);
          }
        } else {
          setError(publish ? "Couldn't publish. Try again." : "Couldn't save. Try again.");
        }
      })
      .finally(() => setSaving(null));
  };

  // Takes the other editor's draft; local unsaved edits are dropped, which is the point.
  const reload = () => {
    setReloading(true);
    api
      .getAgent(agent.id)
      .then((fresh) => {
        setConflict(false);
        setError(null);
        replace(fresh);
      })
      .catch(() => setError("Couldn't reload. Try again."))
      .finally(() => setReloading(false));
  };

  const remove = () => {
    if (
      !window.confirm(`Delete ${agent.name}? This removes every version. Chats that used it stay.`)
    )
      return;
    setDeleting(true);
    onDelete(agent).catch((err) => {
      setError(`Couldn't delete the agent. ${failureOf(err).message}`);
      setDeleting(false);
    });
  };

  const back = () => {
    if (dirty && typeof window !== "undefined" && typeof window.confirm === "function") {
      if (!window.confirm("Leave without saving your draft changes?")) return;
    }
    onBack();
  };

  const open = (next: EditorSection | null) => {
    setSection(next);
    setDraftUp(true);
  };
  // Back to the row or button that opened it; the panel's own back button is gone by then.
  const closeSection = () => {
    const opener = section;
    setSection(null);
    requestAnimationFrame(() => {
      const find = (what: string) => root.current?.querySelector<HTMLElement>(what);
      const back = find(`[data-opens="${opener}"]`);
      (back?.offsetParent ? back : find(".ag-draft h2"))?.focus();
    });
  };
  const showInstructions = () => {
    open(null);
    requestAnimationFrame(() => instructions.current?.focus());
  };
  const toggle = (next: EditorSection) => open(section === next && draftUp ? null : next);

  const cases = evals?.cases.length ?? 0;
  // Reachable even when the count didn't load: the section loads its own.
  const savedTests = (
    <p className="ag-tests">
      {evals === null
        ? null
        : cases === 0
          ? "No saved tests yet. "
          : `${cases} saved ${cases === 1 ? "test" : "tests"}. ${publishCheckCopy(evals.publishCheck, dirty).title}. `}
      <button
        type="button"
        className="ag-test__link"
        data-opens="tests"
        onClick={() => open("tests")}
      >
        {evals === null ? "Saved tests" : cases === 0 ? "Add one" : "View"}
      </button>
    </p>
  );

  const pane = () => {
    switch (section) {
      case null:
        return null;
      case "basics":
        return (
          <BasicsPane
            draft={draft}
            onChange={setDraft}
            isDefault={builtIn}
            photo={
              <PhotoField
                subject={agent.name}
                avatar={
                  <PixelAgentTile glyph={agentGlyph(agent)} src={agent.avatarUrl} size="lg" />
                }
                hasPhoto={Boolean(agent.avatarUrl)}
                onPick={async (dataUrl) =>
                  showPhoto(await api.setAgentAvatar(agent.id, base64Of(dataUrl)))
                }
                onRemove={async () => showPhoto(await api.removeAgentAvatar(agent.id))}
              >
                <span>Everyone with access sees a new photo right away.</span>
              </PhotoField>
            }
          />
        );
      case "instructions":
        return (
          <div className="ag-pane ag-pane--prompt">
            <InstructionsField
              value={draft.systemPrompt}
              onChange={(systemPrompt) => setDraft({ ...draft, systemPrompt })}
              defaults={
                builtIn
                  ? {
                      builtIn,
                      savedUsesDefault: agent.usesDefaultPrompt ?? false,
                      savedPrompt: agent.systemPrompt,
                    }
                  : undefined
              }
            />
          </div>
        );
      case "questions":
        return (
          <div className="ag-pane">
            <OpeningQuestionsField
              questions={draft.openingQuestions}
              onChange={(openingQuestions) => setDraft({ ...draft, openingQuestions })}
            />
          </div>
        );
      case "sources":
        return <KnowledgePane draft={draft} onChange={setDraft} kbs={sources.kbs} />;
      case "tools":
        return (
          <>
            <div className="ag-pane">
              <AgentMcpProfilesPane
                api={api}
                agentId={agent.id}
                servers={sources.servers}
                onBindingChanged={dropServerTools}
                onProfilesChanged={() => setProfileChanges((n) => n + 1)}
              />
              {sources.servers.some((s) => s.tools.length > 0) ? (
                <details className="tl-disclosure" open={draft.toolIds.length > 0}>
                  <summary>Single tools ({draft.toolIds.length} selected)</summary>
                  <div className="tl-disclosure__body">
                    <ToolsPane
                      draft={draft}
                      onChange={setDraft}
                      servers={sources.servers}
                      embedded
                    />
                  </div>
                </details>
              ) : null}
            </div>
            <PipelinePane
              api={api}
              draft={draft}
              onChange={setDraft}
              {...(initialPipelines ? { initialPipelines } : {})}
            />
          </>
        );
      case "answers":
        return <AnswersPane draft={draft} onChange={setDraft} />;
      case "routing":
        return (
          <RoutingPane
            draft={draft}
            onChange={setDraft}
            workspaceExamples={<WorkspaceExamples api={api} agentId={agent.id} />}
          />
        );
      case "tests":
        return (
          <EvalsPane
            api={api}
            agent={agent}
            hasUnsaved={dirty}
            onEvalsChanged={setEvals}
            {...(evals ? { initialEvals: evals } : {})}
          />
        );
      case "feedback":
        return (
          <FeedbackPane
            api={api}
            agentId={agent.id}
            liveVersionId={agent.publishedVersionId ?? null}
            {...(initialAnalytics ? { initialAnalytics } : {})}
          />
        );
      case "share":
        return (
          <AccessPane api={api} agentId={agent.id} {...(initialAccess ? { initialAccess } : {})} />
        );
      case "history":
        return (
          <HistoryPane
            api={api}
            agent={agent}
            draft={draft}
            hasUnsaved={dirty}
            onRolledBack={replace}
            onConflict={() => setConflict(true)}
            {...(initialVersions ? { initialVersions } : {})}
          />
        );
    }
  };

  return (
    <section ref={root} className="ag-editor" aria-label={`Edit ${agent.name}`}>
      <header className="ag-topbar">
        <Crumb onBack={back} />
        <h1 className="ag-topbar__title">{agent.name}</h1>
        <PublishStatus state={status} />
        <span className="ag-spacer" />
        <Button
          variant="ghost"
          size="sm"
          className="ag-wide-only"
          data-opens="feedback"
          aria-pressed={section === "feedback"}
          onClick={() => toggle("feedback")}
        >
          Feedback
        </Button>
        <Button
          variant="ghost"
          size="sm"
          className="ag-wide-only"
          data-opens="share"
          aria-pressed={section === "share"}
          onClick={() => toggle("share")}
        >
          Share
        </Button>
        <MoreMenu
          label="More for this agent"
          items={agentActions({
            builtIn,
            deleting,
            onOpen: open,
            onDelete: remove,
          })}
        />
      </header>
      {conflict ? <ConflictBanner reloading={reloading} onReload={reload} /> : null}

      <div className={cx("ag-work", view === "draft" && "ag-work--draft")}>
        <div className="ag-talk">
          <TalkTabs
            view={view}
            withDraft={oneColumn}
            onChange={(next) => {
              setDraftUp(next === "draft");
              if (next !== "draft") setTalk(next);
            }}
          />
          <div
            className="ag-talk__panel"
            role="tabpanel"
            id="ag-talk-build-panel"
            aria-labelledby="ag-talk-build"
            hidden={view !== "build"}
          >
            <BuildPanel
              api={api}
              draft={draft}
              onDraftChange={setDraft}
              generation={generation}
              generationNow={() => replaced.current}
              initialLog={initialLog}
              onShowInstructions={showInstructions}
            />
          </div>
          <div
            className="ag-talk__panel"
            role="tabpanel"
            id="ag-talk-test-panel"
            aria-labelledby="ag-talk-test"
            hidden={view !== "test"}
          >
            <TestPanel
              api={api}
              agent={agent}
              draft={draft}
              hasUnsaved={dirty}
              evalCaseCount={cases}
              onEvalCaseCreated={reloadEvals}
              onOpenEvals={() => open("tests")}
              savedTests={savedTests}
            />
          </div>
        </div>
        <div
          className="ag-side"
          id="ag-talk-draft-panel"
          {...(oneColumn
            ? { role: "tabpanel", "aria-labelledby": "ag-talk-draft" }
            : { role: "region", "aria-label": "Draft" })}
        >
          {section ? (
            <SectionPanel section={section} onClose={closeSection}>
              {pane()}
            </SectionPanel>
          ) : (
            <DraftOverview
              agent={agent}
              draft={draft}
              sources={sources}
              status={status}
              dirty={dirty}
              attached={attached}
              onOpen={open}
              instructionsRef={instructions}
            />
          )}
        </div>
      </div>

      <footer className="ag-foot">
        {error ? (
          <span className="ag-error" role="alert">
            {error}
          </span>
        ) : (
          <span className="ag-foot__note">{publishNote(status)}</span>
        )}
        <Button
          size="sm"
          disabled={saving !== null || conflict || !dirty}
          onClick={() => save(false)}
        >
          {saving === "draft" ? "Saving…" : "Save draft"}
        </Button>
        <PublishButton
          nextVersion={status.kind === "draft" ? null : agent.version + 1}
          publishing={saving === "publish"}
          disabled={
            saving !== null || conflict || (status.kind === "published" && !status.pendingEdits)
          }
          evalGateBlocked={evalGateBlocked}
          canOverrideGate={Boolean(agent.ownedByMe)}
          onOpenEvals={() => open("tests")}
          onPublish={(note, skipEvalGate) => save(true, note, skipEvalGate)}
        />
      </footer>
    </section>
  );
}
