import type { AgentDto, ProjectDto } from "@rantai/api-client";
import { Icon, PixelAgentTile, cx } from "@rantai/ui";
import { type RefObject, useEffect, useRef, useState } from "react";
import { type ChatMode, DEFAULT_CHAT_MODELS } from "./data";

/** Closes a popover on an outside press or Escape. */
export function useDismiss(ref: RefObject<HTMLElement | null>, open: boolean, onClose: () => void) {
  useEffect(() => {
    if (!open) return;
    const onPointer = (event: MouseEvent) => {
      if (ref.current && !ref.current.contains(event.target as Node)) onClose();
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    document.addEventListener("mousedown", onPointer);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onPointer);
      document.removeEventListener("keydown", onKey);
    };
  }, [ref, open, onClose]);
}

export interface ModePickerProps {
  agents: readonly AgentDto[];
  selectedAgentId: string | null;
  chatMode: ChatMode;
  /** Once a conversation starts, agent/mode stays locked to preserve KB & tool boundaries. */
  locked?: boolean;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onPickMode: (modeId: ChatMode) => void;
  onPickAgent: (agentId: string) => void;
}

/** The composer's leading pill: Just Chat and Knowledge Chat always first, then the user's agents. */
export function ModePicker({
  agents,
  selectedAgentId,
  chatMode,
  locked = false,
  open,
  onOpenChange,
  onPickMode,
  onPickAgent,
}: ModePickerProps) {
  const rootRef = useRef<HTMLDivElement>(null);
  useDismiss(rootRef, open && !locked, () => onOpenChange(false));
  const activeAgent = agents.find((a) => a.id === selectedAgentId) ?? null;
  const isKnowledgeMode = !activeAgent && chatMode === "knowledge-chat";
  const label = activeAgent ? activeAgent.name : isKnowledgeMode ? "Knowledge Chat" : "Just Chat";
  const modeChecked = (id: ChatMode) => !activeAgent && chatMode === id;

  if (locked) {
    return (
      <span
        className={cx("ctx-locked", (activeAgent || isKnowledgeMode) && "ctx-locked--active")}
        aria-label={`Chat mode: ${label} (locked for this conversation)`}
      >
        <PixelAgentTile glyph={isKnowledgeMode ? "globe" : "mascot"} size="sm" />
        <span>{label}</span>
      </span>
    );
  }

  return (
    <div className="ctx-pick" ref={rootRef}>
      <button
        type="button"
        className={cx("ctx-pick__btn", (activeAgent || isKnowledgeMode) && "ctx-pick__btn--active")}
        aria-expanded={open}
        aria-haspopup="menu"
        onClick={() => onOpenChange(!open)}
      >
        <PixelAgentTile glyph={isKnowledgeMode ? "globe" : "mascot"} size="sm" />
        <span>{label}</span>
        <Icon name="chevron-down" size={12} />
      </button>
      {open ? (
        <div className="ctx-pick__menu" role="menu" aria-label="Select chat mode or agent">
          {DEFAULT_CHAT_MODELS.map((mode) => (
            <button
              key={mode.id}
              type="button"
              role="menuitemradio"
              className="ctx-pick__opt"
              aria-checked={modeChecked(mode.id)}
              onClick={() => onPickMode(mode.id)}
            >
              <PixelAgentTile
                glyph={mode.id === "knowledge-chat" ? "globe" : "mascot"}
                size="sm"
                variant="neutral"
              />
              <span className="ctx-pick__opt-text">
                <span>{mode.label}</span>
                <small>{mode.hint}</small>
              </span>
            </button>
          ))}
          {agents.length > 0 ? <hr className="ctx-pick__sep" /> : null}
          {agents.map((a) => (
            <button
              key={a.id}
              type="button"
              role="menuitemradio"
              className="ctx-pick__opt"
              aria-checked={selectedAgentId === a.id}
              onClick={() => onPickAgent(a.id)}
            >
              <PixelAgentTile size="sm" />
              <span>{a.name}</span>
            </button>
          ))}
        </div>
      ) : null}
    </div>
  );
}

export interface ProjectPickerProps {
  projects: readonly ProjectDto[];
  selectedProjectId: string | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onSelect: (id: string | null) => void;
  /** "+ New project" shortcut; hidden when absent. */
  onNewProject?: (() => void) | undefined;
}

export function filterProjects(projects: readonly ProjectDto[], query: string): ProjectDto[] {
  const needle = query.trim().toLowerCase();
  return needle ? projects.filter((p) => p.name.toLowerCase().includes(needle)) : [...projects];
}

/** "in <project>" pill with a searchable list, matching the home mockup. */
export function ProjectPicker({
  projects,
  selectedProjectId,
  open,
  onOpenChange,
  onSelect,
  onNewProject,
}: ProjectPickerProps) {
  const rootRef = useRef<HTMLSpanElement>(null);
  const [query, setQuery] = useState("");
  useDismiss(rootRef, open, () => onOpenChange(false));
  const active = projects.find((p) => p.id === selectedProjectId) ?? null;
  const visible = filterProjects(projects, query);
  const pick = (id: string | null) => {
    onSelect(id);
    setQuery("");
    onOpenChange(false);
  };

  return (
    <span className="ctx-pick ctx-project" ref={rootRef}>
      <span className="ctx-project__in">in</span>
      <button
        type="button"
        className={cx("ctx-pick__btn", active ? "ctx-pick__btn--active" : "ctx-pick__btn--muted")}
        aria-expanded={open}
        aria-haspopup="menu"
        onClick={() => onOpenChange(!open)}
      >
        <Icon name="folder" size={12} />
        <span>{active ? active.name : "No project"}</span>
        <Icon name="chevron-down" size={12} />
      </button>
      {open ? (
        <div
          className="ctx-pick__menu ctx-pick__menu--wide"
          role="menu"
          aria-label="Select project"
        >
          <label className="ctx-pick__search">
            <Icon name="search" size={13} />
            <input
              type="search"
              aria-label="Find a project"
              placeholder="Find a project"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </label>
          <button
            type="button"
            role="menuitemradio"
            className="ctx-pick__opt"
            aria-checked={selectedProjectId === null}
            onClick={() => pick(null)}
          >
            <span>No project</span>
          </button>
          {visible.map((p) => (
            <button
              key={p.id}
              type="button"
              role="menuitemradio"
              className="ctx-pick__opt"
              aria-checked={selectedProjectId === p.id}
              onClick={() => pick(p.id)}
            >
              <Icon name="folder" size={13} />
              <span>{p.name}</span>
            </button>
          ))}
          {visible.length === 0 && query ? (
            <span className="ctx-pick__empty">No matching projects</span>
          ) : null}
          {onNewProject ? (
            <>
              <hr className="ctx-pick__sep" />
              <button
                type="button"
                role="menuitem"
                className="ctx-pick__opt"
                onClick={() => {
                  onOpenChange(false);
                  onNewProject();
                }}
              >
                <Icon name="plus" size={13} />
                <span>New project</span>
              </button>
            </>
          ) : null}
        </div>
      ) : null}
    </span>
  );
}
