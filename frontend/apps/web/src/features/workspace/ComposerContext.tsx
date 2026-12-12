import type { AgentDto, ProjectDto } from "@rantai/api-client";
import { Icon, PixelAgentTile, cx } from "@rantai/ui";
import { type RefObject, useEffect, useRef, useState } from "react";
import {
  DEFAULT_JUST_CHAT_PURPOSE,
  DEFAULT_KNOWLEDGE_CHAT_PURPOSE,
  isBuiltInDefaultAgent,
} from "../agents/agentDraft";
import { agentGlyph } from "../agents/aiDraft";
import { AUTO_MODE, type ChatMode, DEFAULT_CHAT_MODELS } from "./data";

/** Puts focus back on the button that opened a popover. */
export function focusOpener(root: HTMLElement | null) {
  root?.querySelector<HTMLElement>("[aria-expanded]")?.focus();
}

/** Closes a popover on an outside press or Escape. */
export function useDismiss(ref: RefObject<HTMLElement | null>, open: boolean, onClose: () => void) {
  useEffect(() => {
    if (!open) return;
    const onPointer = (event: MouseEvent) => {
      if (ref.current && !ref.current.contains(event.target as Node)) onClose();
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      // The pressed item goes away with the popover; focus returns to what opened it.
      if (ref.current?.contains(document.activeElement)) focusOpener(ref.current);
      onClose();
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
  /** Incognito swaps the pill's tile for the mascot in its spy disguise. */
  incognito?: boolean;
  /** Once a conversation starts, agent/mode stays locked to preserve KB & tool boundaries. */
  locked?: boolean;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onPickMode: (modeId: ChatMode) => void;
  onPickAgent: (agentId: string) => void;
  /** Agents the person turned off; the menu leaves them out, a chat already on one keeps it. */
  isOff?: ((agentId: string) => boolean) | undefined;
  /** Turns one on again from here, for people who cannot open the Agents page. */
  onTurnOn?: ((agentId: string) => void) | undefined;
  /** Opens the Agents page; hidden when the workspace keeps that page to admins. */
  onManage?: (() => void) | undefined;
}

/** The composer's leading pill: Auto first, then Just Chat and Knowledge Chat, then the user's agents. */
export function ModePicker({
  agents,
  selectedAgentId,
  chatMode,
  incognito = false,
  locked = false,
  open,
  onOpenChange,
  onPickMode,
  onPickAgent,
  isOff = () => false,
  onTurnOn,
  onManage,
}: ModePickerProps) {
  const rootRef = useRef<HTMLDivElement>(null);
  useDismiss(rootRef, open && !locked, () => onOpenChange(false));
  const builtInDefaults = agents.filter(isBuiltInDefaultAgent);
  // A chat runs the published version, so an agent that was never published cannot answer one.
  const customAgents = agents.filter(
    (a) => !isBuiltInDefaultAgent(a) && a.publishedVersionId && !isOff(a.id),
  );
  const turnedOff =
    onManage || !onTurnOn ? [] : agents.filter((a) => a.publishedVersionId && isOff(a.id));
  const defaultJustChat =
    builtInDefaults.find((a) => a.intendedPurpose === DEFAULT_JUST_CHAT_PURPOSE) ?? null;
  const defaultKnowledge =
    builtInDefaults.find((a) => a.intendedPurpose === DEFAULT_KNOWLEDGE_CHAT_PURPOSE) ?? null;
  const explicitAgent = agents.find((a) => a.id === selectedAgentId) ?? null;
  const isAuto = !explicitAgent && chatMode === "auto";
  const effectiveAgent = isAuto
    ? null
    : (explicitAgent ?? (chatMode === "knowledge-chat" ? defaultKnowledge : defaultJustChat));
  const isKnowledgeMode = effectiveAgent
    ? effectiveAgent.intendedPurpose === DEFAULT_KNOWLEDGE_CHAT_PURPOSE
    : chatMode === "knowledge-chat";
  const isCustomAgent = effectiveAgent !== null && !isBuiltInDefaultAgent(effectiveAgent);
  const label = isAuto
    ? AUTO_MODE.label
    : effectiveAgent
      ? effectiveAgent.name
      : isKnowledgeMode
        ? "Knowledge Chat"
        : "Just Chat";
  const glyph = incognito
    ? "spy"
    : isAuto
      ? "auto"
      : effectiveAgent
        ? agentGlyph(effectiveAgent)
        : isKnowledgeMode
          ? "globe"
          : "mascot";
  const photo = incognito || isAuto ? null : effectiveAgent?.avatarUrl;
  const modeChecked = (id: ChatMode) => !explicitAgent && chatMode === id;

  if (locked) {
    return (
      <span
        className={cx("ctx-locked", (isCustomAgent || isKnowledgeMode) && "ctx-locked--active")}
        aria-label={`Chat mode: ${label} (locked for this conversation)`}
      >
        <PixelAgentTile glyph={glyph} src={photo} size="sm" />
        <span>{label}</span>
      </span>
    );
  }

  return (
    <div className="ctx-pick" ref={rootRef}>
      <button
        type="button"
        className={cx(
          "ctx-pick__btn",
          (isCustomAgent || isKnowledgeMode) && "ctx-pick__btn--active",
        )}
        aria-expanded={open}
        aria-haspopup="menu"
        onClick={() => onOpenChange(!open)}
      >
        <PixelAgentTile glyph={glyph} src={photo} size="sm" />
        <span>{label}</span>
        <Icon name="chevron-down" size={12} />
      </button>
      {open ? (
        <div
          className="ctx-pick__menu ctx-pick__menu--agents"
          role="menu"
          aria-label="Select chat mode or agent"
        >
          <button
            type="button"
            role="menuitemradio"
            className="ctx-pick__opt"
            aria-checked={isAuto}
            onClick={() => onPickMode("auto")}
          >
            <PixelAgentTile glyph="auto" size="sm" variant="neutral" />
            <span className="ctx-pick__opt-text">
              <span>{AUTO_MODE.label}</span>
              <small>{AUTO_MODE.hint}</small>
            </span>
          </button>
          {builtInDefaults.length > 0
            ? builtInDefaults
                .filter((a) => !isOff(a.id))
                .map((a) => (
                  <button
                    key={a.id}
                    type="button"
                    role="menuitemradio"
                    className="ctx-pick__opt"
                    aria-checked={effectiveAgent?.id === a.id}
                    onClick={() => onPickAgent(a.id)}
                  >
                    <PixelAgentTile
                      glyph={agentGlyph(a)}
                      src={a.avatarUrl}
                      size="sm"
                      variant="neutral"
                    />
                    <span className="ctx-pick__opt-text">
                      <span>{a.name}</span>
                      <small>{a.description || "Workspace default"}</small>
                    </span>
                  </button>
                ))
            : DEFAULT_CHAT_MODELS.map((mode) => (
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
          {customAgents.length > 0 ? <hr className="ctx-pick__sep" /> : null}
          {customAgents.map((a) => (
            <button
              key={a.id}
              type="button"
              role="menuitemradio"
              className="ctx-pick__opt"
              aria-checked={effectiveAgent?.id === a.id}
              onClick={() => onPickAgent(a.id)}
            >
              <PixelAgentTile glyph={agentGlyph(a)} src={a.avatarUrl} size="sm" />
              <span className="ctx-pick__opt-text">
                <span>{a.name}</span>
                {a.description ? <small>{a.description}</small> : null}
              </span>
            </button>
          ))}
          {turnedOff.length > 0 ? <hr className="ctx-pick__sep" /> : null}
          {turnedOff.map((a) => (
            <button
              key={a.id}
              type="button"
              role="menuitem"
              className="ctx-pick__opt ctx-pick__opt--off"
              onClick={() => onTurnOn?.(a.id)}
            >
              <PixelAgentTile glyph={agentGlyph(a)} src={a.avatarUrl} size="sm" />
              <span className="ctx-pick__opt-text">
                <span>{a.name}</span>
                <small>Off for you. Turn on</small>
              </span>
            </button>
          ))}
          {onManage ? (
            <button type="button" role="menuitem" className="ctx-pick__manage" onClick={onManage}>
              <Icon name="sliders" size={14} />
              Manage my agents
            </button>
          ) : null}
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
