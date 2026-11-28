import type { AgentDto, KbDto, ProjectDto } from "@rantai/api-client";
import { Icon, cx } from "@rantai/ui";
import { useState } from "react";
import { ModelPicker } from "./ModelPicker";
import { incognitoCopy } from "./incognito";
import { AgentBand } from "./scene/AgentBand";

export interface ComposerProps {
  incognito: boolean;
  firstName: string;
  model: string;
  onModelChange: (id: string) => void;
  onSend?: (text: string) => void;
  /** Docked under a live thread: no greeting or suggestions. */
  docked?: boolean;
  /** Blocks sending while a response is still streaming. */
  busy?: boolean;
  agents?: readonly AgentDto[];
  selectedAgentId?: string | null;
  onSelectAgent?: (id: string | null) => void;
  projects?: readonly ProjectDto[];
  selectedProjectId?: string | null;
  onSelectProject?: (id: string | null) => void;
  activeKbs?: readonly KbDto[];
  onRemoveKb?: (id: string) => void;
}

const SUGGESTIONS = [
  { icon: "zap", label: "Start a task" },
  { icon: "doc", label: "Summarize content" },
  { icon: "sparkle", label: "Brainstorm ideas" },
] as const;

export function Composer({
  incognito,
  firstName,
  model,
  onModelChange,
  onSend,
  docked = false,
  busy = false,
  agents = [],
  selectedAgentId = null,
  onSelectAgent,
  projects = [],
  selectedProjectId = null,
  onSelectProject,
  activeKbs = [],
  onRemoveKb,
}: ComposerProps) {
  const [text, setText] = useState("");
  const [openMenu, setOpenMenu] = useState<"agent" | "project" | null>(null);
  const copy = incognitoCopy(incognito, firstName);
  const canSend = text.trim().length > 0 && !busy;
  const activeAgent = agents.find((a) => a.id === selectedAgentId) ?? null;
  const activeProject = projects.find((p) => p.id === selectedProjectId) ?? null;
  const isKnowledgeMode = !activeAgent && model === "knowledge-chat";
  const modeLabel = activeAgent
    ? activeAgent.name
    : isKnowledgeMode
      ? "Knowledge Chat"
      : "Just Chat";

  const send = () => {
    if (!canSend) return;
    setOpenMenu(null);
    onSend?.(text.trim());
    setText("");
  };

  return (
    <div className={cx("home", incognito && "home--incognito", docked && "home--docked")}>
      {docked || incognito ? null : <AgentBand className="home__band" />}
      {incognito && !docked ? (
        <span className="incog-banner">
          <Icon name="ghost" size={14} />
          Incognito
        </span>
      ) : null}
      {docked ? null : <h1 className="home__greeting">{copy.greeting}</h1>}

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
            <div className="ctx-pick">
              <button
                type="button"
                className={cx(
                  "ctx-pick__btn",
                  (activeAgent || isKnowledgeMode) && "ctx-pick__btn--active",
                )}
                aria-expanded={openMenu === "agent"}
                onClick={() => setOpenMenu((m) => (m === "agent" ? null : "agent"))}
              >
                <span className="composer__agent-tile" aria-hidden="true">
                  <Icon name={isKnowledgeMode ? "doc" : "bot"} size={12} />
                </span>
                <span>{modeLabel}</span>
                <Icon name="chevron-down" size={12} />
              </button>
              {openMenu === "agent" ? (
                <div className="ctx-pick__menu" role="menu" aria-label="Select chat mode or agent">
                  <button
                    type="button"
                    role="menuitemradio"
                    className="ctx-pick__opt"
                    aria-checked={!activeAgent && !isKnowledgeMode}
                    onClick={() => {
                      onSelectAgent?.(null);
                      onModelChange("just-chat");
                      setOpenMenu(null);
                    }}
                  >
                    <span>Just Chat</span>
                  </button>
                  <button
                    type="button"
                    role="menuitemradio"
                    className="ctx-pick__opt"
                    aria-checked={isKnowledgeMode}
                    onClick={() => {
                      onSelectAgent?.(null);
                      onModelChange("knowledge-chat");
                      setOpenMenu(null);
                    }}
                  >
                    <span>Knowledge Chat</span>
                  </button>
                  {agents.map((a) => (
                    <button
                      key={a.id}
                      type="button"
                      role="menuitemradio"
                      className="ctx-pick__opt"
                      aria-checked={selectedAgentId === a.id}
                      onClick={() => {
                        onSelectAgent?.(a.id);
                        setOpenMenu(null);
                      }}
                    >
                      <span>{a.name}</span>
                    </button>
                  ))}
                </div>
              ) : null}
            </div>

            {copy.note ? (
              <span className="composer__note" role="note">
                <Icon name="ghost" size={13} />
                {copy.note}
              </span>
            ) : (
              <>
                {isKnowledgeMode && activeKbs.length === 0 ? (
                  <span className="ctx-kb-chip">
                    <Icon name="doc" size={11} />
                    <span>All knowledge bases</span>
                  </span>
                ) : null}
                {activeKbs.map((kb) => (
                  <span key={kb.id} className="ctx-kb-chip">
                    <Icon name="doc" size={11} />
                    <span>{kb.name}</span>
                    {onRemoveKb ? (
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
                <div className="ctx-pick composer__meta">
                  {onSelectProject && projects.length > 0 ? (
                    <>
                      <button
                        type="button"
                        className={cx(
                          "ctx-pick__btn",
                          activeProject ? "ctx-pick__btn--active" : "ctx-pick__btn--muted",
                        )}
                        aria-expanded={openMenu === "project"}
                        onClick={() => setOpenMenu((m) => (m === "project" ? null : "project"))}
                      >
                        <Icon name="projects" size={12} />
                        <span>{activeProject ? activeProject.name : "No project"}</span>
                        <Icon name="chevron-down" size={12} />
                      </button>
                      {openMenu === "project" ? (
                        <div className="ctx-pick__menu" role="menu" aria-label="Select project">
                          <button
                            type="button"
                            role="menuitemradio"
                            className="ctx-pick__opt"
                            aria-checked={selectedProjectId === null}
                            onClick={() => {
                              onSelectProject(null);
                              setOpenMenu(null);
                            }}
                          >
                            <span>No project</span>
                          </button>
                          {projects.map((p) => (
                            <button
                              key={p.id}
                              type="button"
                              role="menuitemradio"
                              className="ctx-pick__opt"
                              aria-checked={selectedProjectId === p.id}
                              onClick={() => {
                                onSelectProject(p.id);
                                setOpenMenu(null);
                              }}
                            >
                              <span>{p.name}</span>
                            </button>
                          ))}
                        </div>
                      ) : null}
                    </>
                  ) : (
                    <span>{activeProject ? activeProject.name : "No project"}</span>
                  )}
                </div>
              </>
            )}
          </div>
          <div className="composer__body">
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
              <button type="button" className="composer__tool" aria-label="Attach files">
                <Icon name="plus" size={16} />
              </button>
              <button type="button" className="composer__tool" aria-label="Search the web">
                <Icon name="globe" size={16} />
              </button>
              <span className="composer__spacer" />
              <ModelPicker value={model} onChange={onModelChange} />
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

        {incognito || docked ? null : (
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
        )}
        <p className="hints">
          <kbd>Enter</kbd> send <span aria-hidden="true">·</span> <kbd>Shift+Enter</kbd> new line
        </p>
      </div>
    </div>
  );
}
