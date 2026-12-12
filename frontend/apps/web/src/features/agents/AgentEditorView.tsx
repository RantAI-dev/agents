import type {
  AgentAnalyticsDto,
  AgentDto,
  AgentEvalsResponse,
  AgentMcpProfileDto,
  AgentVersionDto,
  PipelineDto,
  RantaiApi,
} from "@rantai/api-client";
import { Badge, Button, Icon, PixelAgentTile } from "@rantai/ui";
import { useCallback, useEffect, useState } from "react";
import { PhotoField } from "../../components/PhotoField";
import { base64Of } from "../../lib/photo";
import { failureOf } from "../../lib/resource";
import { AccessPane } from "./AccessPane";
import { AgentMcpProfilesPane } from "./AgentMcpProfilesPane";
import {
  AdvancedPane,
  EDITOR_TABS,
  type EditorTab,
  GeneralPane,
  KnowledgePane,
  ToolsPane,
} from "./EditorPanes";
import { EditorSidePanel } from "./EditorSidePanel";
import { EvalsPane } from "./EvalsPane";
import { FeedbackPane } from "./FeedbackPane";
import { HistoryPane } from "./HistoryPane";
import { PipelinePane } from "./PipelinePane";
import { ConflictBanner, PublishButton, PublishStatus } from "./PublishControls";
import { WorkspaceExamples } from "./WorkspaceExamples";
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
import { agentGlyph } from "./aiDraft";
import { isActiveRun, evalGateBlocked as isEvalGateBlocked } from "./evalModel";

export interface AgentEditorViewProps {
  api: RantaiApi;
  agent: AgentDto;
  onBack: () => void;
  onSaved: (agent: AgentDto) => void;
  onDelete: (agent: AgentDto) => Promise<void>;
  initialTab?: EditorTab;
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
  /** Something that went wrong on the way here, such as a photo that did not upload. */
  initialError?: string | undefined;
}

const EVAL_POLL_MS = 2000;

export function AgentEditorView({
  api,
  agent: initialAgent,
  onBack,
  onSaved,
  onDelete,
  initialTab = "general",
  initialSources,
  initialAccess,
  initialPipelines,
  initialVersions,
  initialEvals,
  initialAnalytics,
  initialConflict = false,
  initialError,
}: AgentEditorViewProps) {
  const [agent, setAgent] = useState(initialAgent);
  const [draft, setDraft] = useState<AgentDraft>(() => draftFromAgent(initialAgent));
  const [tab, setTab] = useState<EditorTab>(initialTab);
  const [sources, setSources] = useState<EditorSources>(initialSources ?? { kbs: [], servers: [] });
  const [evals, setEvals] = useState<AgentEvalsResponse | null>(initialEvals ?? null);
  const [saving, setSaving] = useState<"draft" | "publish" | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [error, setError] = useState<string | null>(initialError ?? null);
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

  // Lives here, not in the Evals tab, so Publish unlocks even when the run ends on another tab.
  useEffect(() => {
    if (!runActive) return;
    const timer = setInterval(reloadEvals, EVAL_POLL_MS);
    return () => clearInterval(timer);
  }, [runActive, reloadEvals]);

  const adopt = (next: AgentDto) => {
    setAgent(next);
    setDraft(draftFromAgent(next));
    // A save moves the draft revision, and the publish check is computed against it.
    reloadEvals();
    onSaved(next);
  };

  // Only the photo moves: adopting the whole reply would drop unsaved edits or hide a conflict.
  const showPhoto = (next: AgentDto) => {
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
    setSaving(publish ? "publish" : "draft");
    setError(null);
    saveAgentDraft(api, agent.id, draft, publish, {
      expectedDraftRevision: agent.draftRevision,
      changeSummary,
      skipEvalGate,
    })
      .then((saved) => {
        setConflict(false);
        adopt(saved);
      })
      .catch((err) => {
        if (isDraftConflict(err)) {
          if (publish && evalGateBlocked && !skipEvalGate) {
            setError("Publish blocked: run and pass Evals for the current draft first.");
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
        adopt(fresh);
      })
      .catch(() => setError("Couldn't reload. Try again."))
      .finally(() => setReloading(false));
  };

  const remove = () => {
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

  const counts: Partial<Record<EditorTab, number>> = {
    knowledge: draft.kbIds.length,
    tools: draft.toolIds.length,
    pipeline: draft.pipelineIds.length,
    evals: evals?.cases.length ?? 0,
  };

  return (
    <section className="ag-editor" aria-label={`Edit ${agent.name}`}>
      <header className="ag-topbar">
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label="Back to agents"
          icon={<Icon name="chevron-left" size={16} />}
          onClick={back}
        />
        <PixelAgentTile glyph={agentGlyph(agent)} src={agent.avatarUrl} size="sm" />
        <span className="ag-topbar__title">{agent.name}</span>
        {builtIn ? <Badge tone="accent">Default</Badge> : null}
        <PublishStatus state={status} dirty={dirty} />
        <span className="ag-spacer" />
        {error ? (
          <span className="ag-error" role="alert">
            {error}
          </span>
        ) : null}
        <Button size="sm" disabled={saving !== null || conflict} onClick={() => save(false)}>
          {saving === "draft" ? "Saving…" : "Save draft"}
        </Button>
        <PublishButton
          nextVersion={agent.version + 1}
          publishing={saving === "publish"}
          disabled={
            saving !== null || conflict || (status.kind === "published" && !status.pendingEdits)
          }
          evalGateBlocked={evalGateBlocked}
          canOverrideGate={Boolean(agent.ownedByMe)}
          onOpenEvals={() => setTab("evals")}
          onPublish={(note, skipEvalGate) => save(true, note, skipEvalGate)}
        />
      </header>
      {conflict ? <ConflictBanner reloading={reloading} onReload={reload} /> : null}

      <div className="ag-split ag-split--editor">
        <div className="ag-cfg">
          <div className="ag-tabline" role="tablist" aria-label="Agent settings">
            {EDITOR_TABS.map((t) => (
              <button
                key={t.id}
                type="button"
                role="tab"
                id={`ag-tab-${t.id}`}
                aria-selected={tab === t.id}
                aria-controls="ag-tabpanel"
                className="ag-tab"
                onClick={() => setTab(t.id)}
              >
                {t.label}
                {counts[t.id] ? <span className="ag-tab__count">{counts[t.id]}</span> : null}
              </button>
            ))}
          </div>
          <div
            className="ag-cfg__scroll"
            role="tabpanel"
            id="ag-tabpanel"
            aria-labelledby={`ag-tab-${tab}`}
          >
            {tab === "general" ? (
              <GeneralPane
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
                workspaceExamples={<WorkspaceExamples api={api} agentId={agent.id} />}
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
            ) : null}
            {tab === "knowledge" ? (
              <KnowledgePane draft={draft} onChange={setDraft} kbs={sources.kbs} />
            ) : null}
            {tab === "tools" ? (
              <div className="ag-pane">
                <AgentMcpProfilesPane
                  api={api}
                  agentId={agent.id}
                  servers={sources.servers}
                  onBindingChanged={dropServerTools}
                />
                {sources.servers.some((s) => s.tools.length > 0) ? (
                  <details className="tl-disclosure" open={draft.toolIds.length > 0}>
                    <summary>Direct tool bindings ({draft.toolIds.length} selected)</summary>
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
            ) : null}
            {tab === "pipeline" ? (
              <PipelinePane
                api={api}
                draft={draft}
                onChange={setDraft}
                {...(initialPipelines ? { initialPipelines } : {})}
              />
            ) : null}
            {tab === "evals" ? (
              <EvalsPane
                api={api}
                agent={agent}
                hasUnsaved={dirty}
                onEvalsChanged={setEvals}
                {...(evals ? { initialEvals: evals } : {})}
              />
            ) : null}
            {tab === "feedback" ? (
              <FeedbackPane
                api={api}
                agentId={agent.id}
                liveVersionId={agent.publishedVersionId ?? null}
                {...(initialAnalytics ? { initialAnalytics } : {})}
              />
            ) : null}
            {tab === "access" ? (
              <AccessPane
                api={api}
                agentId={agent.id}
                draft={draft}
                onChange={setDraft}
                onDelete={remove}
                deleting={deleting}
                canDelete={!builtIn}
                {...(initialAccess ? { initialAccess } : {})}
              />
            ) : null}
            {tab === "history" ? (
              <HistoryPane
                api={api}
                agent={agent}
                draft={draft}
                hasUnsaved={dirty}
                onRolledBack={adopt}
                onConflict={() => setConflict(true)}
                {...(initialVersions ? { initialVersions } : {})}
              />
            ) : null}
            {tab === "advanced" ? <AdvancedPane draft={draft} onChange={setDraft} /> : null}
          </div>
        </div>
        <EditorSidePanel
          api={api}
          agent={agent}
          draft={draft}
          onDraftChange={setDraft}
          hasUnsaved={dirty}
          evalCaseCount={evals?.cases.length ?? 0}
          onEvalCaseCreated={reloadEvals}
          onOpenEvals={() => setTab("evals")}
        />
      </div>
    </section>
  );
}
