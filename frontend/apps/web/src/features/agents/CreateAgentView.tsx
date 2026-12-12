import type { RantaiApi } from "@rantai/api-client";
import { Badge, Button, Icon, PixelAgentTile, Segmented } from "@rantai/ui";
import { useEffect, useState } from "react";
import { MODEL_OPTIONS } from "../workspace/data";
import { AgentPreviewCard } from "./AgentPreviewCard";
import { type BuilderLine, BuilderStudio } from "./BuilderStudio";
import { CreateManualForm } from "./CreateManualForm";
import {
  type AgentDraft,
  BUILDER_STEPS,
  type StarterTemplate,
  applyBuilderAnswer,
  draftFromTemplate,
} from "./agentDraft";
import { type EditorSources, loadEditorSources } from "./agentsApi";
import { agentGlyph, diffDrafts, draftWithAi, mergeDraft } from "./aiDraft";
import type { DraftChange } from "./buildRequest";
import "./agentCreate.css";

type CreateMode = "ai" | "manual";

const MODES: ReadonlyArray<{ value: CreateMode; label: string }> = [
  { value: "ai", label: "Build with AI" },
  { value: "manual", label: "Configure manually" },
];

export interface CreateAgentViewProps {
  api: RantaiApi;
  initialDraft: AgentDraft;
  onBack: () => void;
  /** Persists the draft (published when `publish`); nothing is saved before this. */
  onCreate: (draft: AgentDraft, publish: boolean, photo: string | null) => Promise<void>;
  initialManual?: boolean;
  /** Preloaded knowledge bases and MCP servers (tests); otherwise fetched on mount. */
  initialSources?: EditorSources;
}

function opening(draft: AgentDraft): BuilderLine[] {
  const first = BUILDER_STEPS[0];
  const greet = draft.name
    ? `Starting from ${draft.name}. Change anything, or answer a few questions.`
    : "Let's build an agent. Answer a few quick questions; the draft updates as you go.";
  return [
    { id: 0, from: "builder", text: greet },
    ...(first ? [{ id: 1, from: "builder" as const, text: first.question }] : []),
  ];
}

export function modelLabel(id: string): string {
  return MODEL_OPTIONS.find((m) => m.id === id)?.label ?? id;
}

const nextPrompt = (at: number) =>
  BUILDER_STEPS[at]?.question ??
  "Your draft is ready. Save or publish it, or tell me what to change.";

export function CreateAgentView({
  api,
  initialDraft,
  onBack,
  onCreate,
  initialManual = false,
  initialSources,
}: CreateAgentViewProps) {
  const [draft, setDraft] = useState<AgentDraft>(initialDraft);
  // Held here until the agent exists: the photo is stored under its id.
  const [photo, setPhoto] = useState<string | null>(null);
  const [photoBusy, setPhotoBusy] = useState(false);
  const [lines, setLines] = useState<BuilderLine[]>(() => opening(initialDraft));
  const [step, setStep] = useState(0);
  const [mode, setMode] = useState<CreateMode>(initialManual ? "manual" : "ai");
  const [sources, setSources] = useState<EditorSources>(initialSources ?? { kbs: [], servers: [] });
  const [thinking, setThinking] = useState(false);
  const [saving, setSaving] = useState<"draft" | "publish" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const current = BUILDER_STEPS[step];
  const modelName = modelLabel(draft.modelId);

  useEffect(() => {
    if (initialSources) return;
    let active = true;
    void loadEditorSources(api).then((loaded) => {
      if (active) setSources(loaded);
    });
    return () => {
      active = false;
    };
  }, [api, initialSources]);

  const say = (said: string, reply: string, changes: DraftChange[] = []) =>
    setLines((l) => [
      ...l,
      { id: l.length, from: "user", text: said },
      { id: l.length + 1, from: "builder", text: reply, changes },
    ]);

  /** One-tap chips stay instant and local; they map onto a known field. */
  const pick = (chip: string) => {
    if (!current) return;
    const next = applyBuilderAnswer(draft, current.id, chip);
    setDraft(next);
    say(chip, nextPrompt(step + 1), diffDrafts(draft, next));
    setStep((s) => s + 1);
  };

  const startFrom = (template: StarterTemplate) => {
    const next = draftFromTemplate(template);
    setDraft(next);
    setLines(opening(next));
  };

  /** Typed text goes to the drafting model; offline, the step's own rule answers instead. */
  const ask = (text: string) => {
    const t = text.trim();
    if (!t || thinking) return;
    setThinking(true);
    const asked = current;
    const prompt = asked ? `${asked.question}\nAnswer: ${t}` : t;
    void draftWithAi(api, draft, prompt).then((result) => {
      const local =
        result.source === "offline" && asked ? applyBuilderAnswer(draft, asked.id, t) : null;
      const next = local ?? result.draft;
      setDraft((now) => mergeDraft(draft, next, now));
      const changes = local ? diffDrafts(draft, local) : result.changes;
      if (asked) {
        say(t, nextPrompt(step + 1), changes);
        setStep((s) => s + 1);
      } else {
        say(
          t,
          changes.length === 0
            ? "Nothing to change there."
            : result.summary || "Updated the draft.",
          changes,
        );
      }
      setThinking(false);
    });
  };

  const save = (publish: boolean) => {
    setSaving(publish ? "publish" : "draft");
    setError(null);
    onCreate(draft, publish, photo).catch(() => {
      setError(publish ? "Couldn't publish the agent. Try again." : "Couldn't save the draft.");
      setSaving(null);
    });
  };

  return (
    <section className="acr" aria-label="Create agent">
      <header className="acr-bar">
        <div className="acr-bar__lead">
          <Button
            variant="ghost"
            size="sm"
            icon={<Icon name="chevron-left" size={15} />}
            onClick={onBack}
          >
            Agents
          </Button>
          <span className="acr-bar__sep" aria-hidden="true">
            /
          </span>
          <span className="acr-bar__crumb">
            <PixelAgentTile size="sm" glyph={agentGlyph(draft)} src={photo} />
            <span className="acr-bar__name">{draft.name.trim() || "New agent"}</span>
            <Badge tone="neutral">Draft</Badge>
          </span>
        </div>
        <Segmented
          label="How to set up this agent"
          className="acr-mode"
          options={MODES}
          value={mode}
          onChange={setMode}
        />
        <div className="acr-bar__actions">
          {error ? (
            <p className="acr-alert" role="alert" title={error}>
              <Icon name="alert" size={14} />
              <span>{error}</span>
            </p>
          ) : null}
          <Button
            size="sm"
            disabled={saving !== null || photoBusy || thinking}
            aria-busy={saving === "draft"}
            onClick={() => save(false)}
          >
            {saving === "draft" ? "Saving…" : "Save draft"}
          </Button>
          <Button
            variant="primary"
            size="sm"
            disabled={saving !== null || photoBusy || thinking}
            aria-busy={saving === "publish"}
            onClick={() => save(true)}
          >
            {saving === "publish" ? "Publishing…" : "Publish agent"}
          </Button>
        </div>
      </header>

      <div className="acr-split">
        <div className="acr-work">
          {mode === "manual" ? (
            <CreateManualForm
              draft={draft}
              modelLabel={modelName}
              sources={sources}
              onChange={setDraft}
              photo={photo}
              onPhoto={setPhoto}
              photoBusy={photoBusy}
              onPhotoBusy={setPhotoBusy}
            />
          ) : (
            <BuilderStudio
              lines={lines}
              step={step}
              thinking={thinking}
              onPick={pick}
              onAsk={ask}
              onTemplate={startFrom}
            />
          )}
        </div>
        <AgentPreviewCard draft={draft} modelLabel={modelName} photo={photo} />
      </div>
    </section>
  );
}
