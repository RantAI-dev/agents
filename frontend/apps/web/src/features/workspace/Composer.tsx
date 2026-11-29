import type { AgentDto, KbDto, ProjectDto } from "@rantai/api-client";
import { Icon, cx } from "@rantai/ui";
import { useRef, useState } from "react";
import { DEFAULT_JUST_CHAT_PURPOSE, DEFAULT_KNOWLEDGE_CHAT_PURPOSE } from "../agents/agentDraft";
import { ModePicker, ProjectPicker } from "./ComposerContext";
import { ModelPicker } from "./ModelPicker";
import {
  ATTACH_ACCEPT,
  type Attachment,
  formatBytes,
  readAttachment,
  withAttachment,
} from "./attachments";
import { type ChatMode, isDefaultMode } from "./data";
import { Glyph } from "./glyphs";
import { incognitoCopy } from "./incognito";
import { AgentBand } from "./scene/AgentBand";

export interface ComposerProps {
  incognito: boolean;
  firstName: string;
  model: string;
  onModelChange: (id: string) => void;
  /** Default chat mode (`just-chat` | `knowledge-chat`), separate from the LLM model. */
  chatMode?: ChatMode;
  onChatModeChange?: (mode: ChatMode) => void;
  onSend?: (text: string) => void;
  /** Docked under a live thread: locks mode/agent and hides project picker, while model stays switchable. */
  docked?: boolean;
  /** Blocks sending while a response is still streaming. */
  busy?: boolean;
  agents?: readonly AgentDto[];
  selectedAgentId?: string | null;
  onSelectAgent?: (id: string | null) => void;
  projects?: readonly ProjectDto[];
  selectedProjectId?: string | null;
  onSelectProject?: (id: string | null) => void;
  /** "+ New project" in the project picker. */
  onNewProject?: () => void;
  activeKbs?: readonly KbDto[];
  onRemoveKb?: (id: string) => void;
}

const SUGGESTIONS = [
  { icon: "zap", label: "Start a task" },
  { icon: "doc", label: "Summarize content" },
  { icon: "sparkle", label: "Brainstorm ideas" },
] as const;

type Backdrop = "dither" | "off";
const BACKDROP_KEY = "rantai.home.backdrop";

function readBackdrop(): Backdrop {
  try {
    return globalThis.localStorage?.getItem(BACKDROP_KEY) === "off" ? "off" : "dither";
  } catch {
    return "dither";
  }
}

function BackdropToggle({ value, onChange }: { value: Backdrop; onChange: (v: Backdrop) => void }) {
  const options: { id: Backdrop; label: string }[] = [
    { id: "dither", label: "Dither" },
    { id: "off", label: "Off" },
  ];
  return (
    <fieldset className="bg-switch" aria-label="Backdrop">
      {options.map((o) => (
        <label key={o.id} className={cx("bg-switch__opt", value === o.id && "is-on")}>
          <input
            type="radio"
            className="sr-only"
            name="home-backdrop"
            value={o.id}
            checked={value === o.id}
            onChange={() => onChange(o.id)}
          />
          {o.label}
        </label>
      ))}
    </fieldset>
  );
}

export function Composer({
  incognito,
  firstName,
  model,
  onModelChange,
  chatMode,
  onChatModeChange,
  onSend,
  docked = false,
  busy = false,
  agents = [],
  selectedAgentId = null,
  onSelectAgent,
  projects = [],
  selectedProjectId = null,
  onSelectProject,
  onNewProject,
  activeKbs = [],
  onRemoveKb,
}: ComposerProps) {
  const [text, setText] = useState("");
  const [openMenu, setOpenMenu] = useState<"agent" | "project" | null>(null);
  const [attachment, setAttachment] = useState<Attachment | null>(null);
  const [attachError, setAttachError] = useState<string | null>(null);
  const [backdrop, setBackdrop] = useState<Backdrop>(readBackdrop);
  const fileRef = useRef<HTMLInputElement>(null);
  const copy = incognitoCopy(incognito, firstName);
  const canSend = (text.trim().length > 0 || attachment !== null) && !busy;
  const activeProject = projects.find((p) => p.id === selectedProjectId) ?? null;
  const effectiveMode: ChatMode = chatMode ?? (isDefaultMode(model) ? model : "just-chat");
  const explicitAgent = agents.find((a) => a.id === selectedAgentId) ?? null;
  const defaultJust = agents.find((a) => a.intendedPurpose === DEFAULT_JUST_CHAT_PURPOSE) ?? null;
  const defaultKnowledge =
    agents.find((a) => a.intendedPurpose === DEFAULT_KNOWLEDGE_CHAT_PURPOSE) ?? null;
  const effectiveAgent =
    explicitAgent ?? (effectiveMode === "knowledge-chat" ? defaultKnowledge : defaultJust);
  const isKnowledgeMode = effectiveAgent
    ? effectiveAgent.intendedPurpose === DEFAULT_KNOWLEDGE_CHAT_PURPOSE
    : effectiveMode === "knowledge-chat";
  const showsAllKbsChip =
    isKnowledgeMode && activeKbs.length === 0 && (effectiveAgent?.kbIds.length ?? 0) === 0;
  const effectiveModel = isDefaultMode(model) ? "auto" : model;

  const pickMode = (modeId: ChatMode) => {
    onSelectAgent?.(null);
    onChatModeChange?.(modeId);
    setOpenMenu(null);
  };

  const send = () => {
    if (!canSend) return;
    setOpenMenu(null);
    onSend?.(withAttachment(text.trim(), attachment));
    setText("");
    setAttachment(null);
    setAttachError(null);
  };

  const chooseBackdrop = (value: Backdrop) => {
    setBackdrop(value);
    try {
      globalThis.localStorage?.setItem(BACKDROP_KEY, value);
    } catch {
      // Storage can be blocked; the choice still holds for this page.
    }
  };

  const attach = async (file: File | undefined) => {
    if (!file) return;
    const result = await readAttachment(file);
    if (result.ok) {
      setAttachment(result.attachment);
      setAttachError(null);
    } else {
      setAttachError(result.error);
    }
  };

  const showBand = !docked;
  const suggestions =
    incognito || docked ? null : (
      <div className="sugg">
        {SUGGESTIONS.map((s) => (
          <button
            key={s.label}
            type="button"
            className="sugg__chip"
            onClick={() => setText(`${s.label}: `)}
          >
            <Icon name={s.icon} size={14} />
            {s.label}
          </button>
        ))}
      </div>
    );

  return (
    <div className={cx("home", incognito && "home--incognito", docked && "home--docked")}>
      {showBand && backdrop === "dither" ? (
        <AgentBand className="home__band" incognito={incognito} />
      ) : null}
      {showBand ? (
        <div className="home__backdrop">
          <BackdropToggle value={backdrop} onChange={chooseBackdrop} />
        </div>
      ) : null}
      {incognito && !docked ? (
        <span className="incog-banner swap-in">
          <Icon name="ghost" size={14} />
          Incognito
        </span>
      ) : null}
      {/* Keyed so the new greeting remounts and fades up instead of snapping in place. */}
      {docked ? null : (
        <h1 key={copy.greeting} className="home__greeting swap-in">
          {copy.greeting}
        </h1>
      )}
      {suggestions}

      <div className="composer-wrap">
        <form
          className="composer"
          aria-label={incognito ? "Incognito message" : "Message"}
          onSubmit={(event) => {
            event.preventDefault();
            send();
          }}
        >
          <div className="composer__ctx">
            <ModePicker
              agents={agents}
              selectedAgentId={selectedAgentId}
              chatMode={effectiveMode}
              incognito={incognito}
              locked={docked}
              open={openMenu === "agent"}
              onOpenChange={(open) => setOpenMenu(open ? "agent" : null)}
              onPickMode={pickMode}
              onPickAgent={(id) => {
                onSelectAgent?.(id);
                setOpenMenu(null);
              }}
            />

            {copy.note ? (
              <span className="composer__note swap-in" role="note">
                <Icon name="ghost" size={13} />
                {copy.note}
              </span>
            ) : (
              <>
                {docked ? null : onSelectProject ? (
                  <ProjectPicker
                    projects={projects}
                    selectedProjectId={selectedProjectId}
                    open={openMenu === "project"}
                    onOpenChange={(open) => setOpenMenu(open ? "project" : null)}
                    onSelect={onSelectProject}
                    onNewProject={onNewProject}
                  />
                ) : (
                  <span className="composer__meta">
                    in {activeProject ? activeProject.name : "No project"}
                  </span>
                )}
                {showsAllKbsChip ? (
                  <span className="ctx-kb-chip">
                    <Icon name="doc" size={11} />
                    <span>All knowledge bases</span>
                  </span>
                ) : null}
                {activeKbs.map((kb) => (
                  <span key={kb.id} className="ctx-kb-chip">
                    <Icon name="doc" size={11} />
                    <span>{kb.name}</span>
                    {onRemoveKb && !docked ? (
                      <button
                        type="button"
                        className="ctx-kb-chip__x"
                        aria-label={`Remove ${kb.name}`}
                        onClick={() => onRemoveKb(kb.id)}
                      >
                        <Icon name="x" size={10} />
                      </button>
                    ) : null}
                  </span>
                ))}
              </>
            )}
          </div>
          <div className="composer__body">
            {attachment ? (
              <div className="composer__files">
                <span className="file-chip">
                  <Glyph name="paperclip" size={13} />
                  <span className="file-chip__name">{attachment.name}</span>
                  <span className="file-chip__size">{formatBytes(attachment.size)}</span>
                  <button
                    type="button"
                    className="ctx-kb-chip__x"
                    aria-label={`Remove ${attachment.name}`}
                    onClick={() => setAttachment(null)}
                  >
                    <Icon name="x" size={10} />
                  </button>
                </span>
              </div>
            ) : null}
            {attachError ? (
              <p className="composer__file-error" role="alert">
                {attachError}
              </p>
            ) : null}
            <textarea
              className="composer__input"
              aria-label="Message"
              placeholder={copy.placeholder}
              rows={2}
              value={text}
              onChange={(event) => setText(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && !event.shiftKey) {
                  event.preventDefault();
                  send();
                }
              }}
            />
            <div className="composer__bar">
              <input
                ref={fileRef}
                type="file"
                accept={ATTACH_ACCEPT}
                className="sr-only"
                tabIndex={-1}
                aria-hidden="true"
                onChange={(event) => {
                  void attach(event.target.files?.[0]);
                  event.target.value = "";
                }}
              />
              <button
                type="button"
                className="composer__tool"
                aria-label="Attach file"
                title="Attach a .txt, .md, .json or .csv file"
                onClick={() => fileRef.current?.click()}
              >
                <Icon name="plus" size={16} />
              </button>
              <span className="composer__spacer" />
              <ModelPicker value={effectiveModel} onChange={onModelChange} />
              <button
                type="submit"
                className="composer__send"
                aria-label="Send"
                disabled={!canSend}
              >
                <Icon name="arrow-up" size={16} />
              </button>
            </div>
          </div>
        </form>
        <p className="hints">
          <kbd>Enter</kbd> send <span aria-hidden="true">·</span> <kbd>Shift+Enter</kbd> new line
        </p>
      </div>
    </div>
  );
}
