import type {
  AgentDto,
  AssetSelection,
  ChatAttachmentDto,
  KbDto,
  PrismIntent,
  PrismRef,
  ProjectDto,
} from "@rantai/api-client";
import { Icon, cx } from "@rantai/ui";
import {
  type ClipboardEvent,
  type DragEvent,
  type ReactNode,
  useEffect,
  useRef,
  useState,
} from "react";
import type { RantaiApi } from "../../lib/api";
import { DEFAULT_JUST_CHAT_PURPOSE, DEFAULT_KNOWLEDGE_CHAT_PURPOSE } from "../agents/agentDraft";
import { AssetChips } from "../assets/AssetChips";
import { type AssetPick, assetSelectionsOf } from "../assets/assetBrowser";
import { AttachModal, type AttachTab } from "./AttachModal";
import { ModePicker, ProjectPicker } from "./ComposerContext";
import { ContextChips } from "./ContextChips";
import { ModelPicker } from "./ModelPicker";
import { PlusMenu, type PlusSub } from "./PlusMenu";
import { type StagedFile, inlinedOf, uploadedOf, withAttachments } from "./attachments";
import {
  type ChatContextControls,
  type DesignPick,
  INITIAL_CHAT_CONTEXT,
  type PrismPick,
  useCatalog,
} from "./chatContext";
import { dragHasFiles, isUploadShortcut, pastedFiles, useAutoGrow } from "./composerInput";
import { type ChatMode, DEFAULT_MODEL_ID, isDefaultMode, normalizeModelId } from "./data";
import { incognitoCopy } from "./incognito";
import { AgentBand } from "./scene/AgentBand";
import { useStagedFiles } from "./useStagedFiles";
import "./attachMenu.css";

/** Per-turn context that travels with the text; per-chat context lives in the shell. */
export interface SendExtras {
  prismIds: string[];
  /** Files uploaded through `/v1/files`; the text stays clean of inlined content. */
  attachments?: ChatAttachmentDto[];
  /** Saved images picked for this turn and how each may be used. */
  assetSelections?: AssetSelection[];
  prismIntent?: PrismIntent | undefined;
  focusPrism?: PrismRef | null | undefined;
  retryOf?: string | null | undefined;
}

/** Per-chat context the shell owns, so it survives the composer remounting once docked. */
export type ComposerContextProps = Pick<
  ChatContextControls,
  "designSystem" | "toolIds" | "useMemory" | "setDesignSystem" | "toggleTool" | "setUseMemory"
> & { clearTools: () => void };

export interface ComposerProps {
  incognito: boolean;
  firstName: string;
  model: string;
  onModelChange: (id: string) => void;
  /** Default chat mode (`just-chat` | `knowledge-chat`), separate from the LLM model. */
  chatMode?: ChatMode;
  onChatModeChange?: (mode: ChatMode) => void;
  editTarget?: ReactNode;
  onSend?: (text: string, extras: SendExtras) => void;
  /** Aborts the streaming answer; the Send button becomes Stop while `busy`. */
  onStop?: () => void;
  /** Loads knowledge, design systems, tools and prisms for the `+` menu. */
  api?: RantaiApi;
  context?: ComposerContextProps;
  /** Docked under a live thread: locks mode/agent and hides project picker, while model stays switchable. */
  docked?: boolean;
  /** Blocks sending while a response is still streaming. */
  busy?: boolean;
  /** Stop was pressed and the answer is being ended. */
  stopping?: boolean;
  agents?: readonly AgentDto[];
  selectedAgentId?: string | null;
  onSelectAgent?: (id: string | null) => void;
  isAgentOff?: ((agentId: string) => boolean) | undefined;
  onTurnAgentOn?: ((agentId: string) => void) | undefined;
  onManageAgents?: (() => void) | undefined;
  projects?: readonly ProjectDto[];
  selectedProjectId?: string | null;
  onSelectProject?: (id: string | null) => void;
  /** "+ New project" in the project picker. */
  onNewProject?: () => void;
  activeKbs?: readonly KbDto[];
  onRemoveKb?: (id: string) => void;
  onToggleKb?: (kb: KbDto) => void;
  /** Opens the `+` menu (and a submenu) on first render: tests and screenshots. */
  defaultPlus?: PlusSub | "menu" | null;
  defaultAttach?: AttachTab | null;
  /** The saved chat, so the Assets tab can list its images; `null` before it exists. */
  chatId?: string | null;
}

/** Send needs text or a settled file, and waits while any file is still uploading. */
export function canSendTurn(text: string, files: readonly StagedFile[], busy: boolean): boolean {
  if (busy || files.some((f) => f.status === "uploading")) return false;
  return text.trim().length > 0 || files.some((f) => f.status === "ready");
}

/** Local stand-in when no shell owns the per-chat context (tests, previews). */
function useLocalContext(): ComposerContextProps {
  const [designSystem, setDesignSystem] = useState<DesignPick | null>(null);
  const [toolIds, setToolIds] = useState<string[]>([]);
  const [useMemory, setUseMemory] = useState(INITIAL_CHAT_CONTEXT.useMemory);
  return {
    designSystem,
    toolIds,
    useMemory,
    setDesignSystem,
    setUseMemory,
    toggleTool: (id) =>
      setToolIds((ids) => (ids.includes(id) ? ids.filter((x) => x !== id) : [...ids, id])),
    clearTools: () => setToolIds([]),
  };
}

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
  editTarget,
  onSend,
  onStop,
  api,
  context: sharedContext,
  docked = false,
  busy = false,
  stopping = false,
  agents = [],
  selectedAgentId = null,
  onSelectAgent,
  isAgentOff,
  onTurnAgentOn,
  onManageAgents,
  projects = [],
  selectedProjectId = null,
  onSelectProject,
  onNewProject,
  activeKbs = [],
  onRemoveKb,
  onToggleKb,
  defaultPlus = null,
  defaultAttach = null,
  chatId = null,
}: ComposerProps) {
  const [text, setText] = useState("");
  const [openMenu, setOpenMenu] = useState<"agent" | "project" | "plus" | null>(
    defaultPlus ? "plus" : null,
  );
  const [attachTab, setAttachTab] = useState<AttachTab | null>(defaultAttach);
  const staged = useStagedFiles({ api, incognito });
  const files = staged.files;
  const [prisms, setPrisms] = useState<PrismPick[]>([]);
  const [assetPicks, setAssetPicks] = useState<AssetPick[]>([]);
  // Picks belong to one chat's images; another chat would refuse them.
  // biome-ignore lint/correctness/useExhaustiveDependencies: reset only when the chat changes.
  useEffect(() => setAssetPicks([]), [chatId]);
  const attachErrors = staged.errors;
  const [dragging, setDragging] = useState(false);
  const [backdrop, setBackdrop] = useState<Backdrop>(readBackdrop);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const localContext = useLocalContext();
  const ctx = sharedContext ?? localContext;
  const { catalog, loading } = useCatalog(api, openMenu === "plus" || attachTab !== null);
  useAutoGrow(inputRef, text);
  const copy = incognitoCopy(incognito, firstName);
  const canSend = canSendTurn(text, files, busy);
  const activeProject = projects.find((p) => p.id === selectedProjectId) ?? null;
  const effectiveMode: ChatMode = chatMode ?? (isDefaultMode(model) ? model : "just-chat");
  const explicitAgent = agents.find((a) => a.id === selectedAgentId) ?? null;
  const defaultJust = agents.find((a) => a.intendedPurpose === DEFAULT_JUST_CHAT_PURPOSE) ?? null;
  const defaultKnowledge =
    agents.find((a) => a.intendedPurpose === DEFAULT_KNOWLEDGE_CHAT_PURPOSE) ?? null;
  // In Auto the server picks the agent per turn, so no agent's KBs or tools are implied here.
  const effectiveAgent =
    explicitAgent ??
    (effectiveMode === "auto"
      ? null
      : effectiveMode === "knowledge-chat"
        ? defaultKnowledge
        : defaultJust);
  const isKnowledgeMode = effectiveAgent
    ? effectiveAgent.intendedPurpose === DEFAULT_KNOWLEDGE_CHAT_PURPOSE
    : effectiveMode === "knowledge-chat";
  const showsAllKbsChip =
    isKnowledgeMode && activeKbs.length === 0 && (effectiveAgent?.kbIds.length ?? 0) === 0;
  const effectiveModel = isDefaultMode(model) ? DEFAULT_MODEL_ID : normalizeModelId(model);

  const pickMode = (modeId: ChatMode) => {
    onSelectAgent?.(null);
    onChatModeChange?.(modeId);
    setOpenMenu(null);
  };

  const send = () => {
    if (!canSend) return;
    setOpenMenu(null);
    // The sent turn renders from server URLs, so thumbnails can go; failed files are dropped.
    for (const f of files) if (f.status === "error") staged.remove(f.id);
    const sent = staged.release({ revokePreviews: true });
    const attachments = uploadedOf(sent);
    const prompt = text.trim();
    // Only an offline composer (no upload API) inlines text files as fenced blocks.
    const content = api ? prompt : withAttachments(prompt, inlinedOf(sent));
    const assetSelections = incognito ? [] : assetSelectionsOf(assetPicks);
    onSend?.(content, {
      prismIds: prisms.map((p) => p.id),
      ...(attachments.length > 0 ? { attachments } : {}),
      ...(assetSelections.length > 0 ? { assetSelections } : {}),
    });
    setText("");
    setPrisms([]);
    setAssetPicks([]);
  };

  const addFiles = (list: FileList | null) => staged.add(list);

  const openAttach = (tab: AttachTab = "all") => {
    setOpenMenu(null);
    setAttachTab(tab);
  };

  const onDrop = (event: DragEvent<HTMLFormElement>) => {
    if (!dragHasFiles(event.dataTransfer?.types)) return;
    event.preventDefault();
    setDragging(false);
    addFiles(event.dataTransfer.files);
  };

  const onPaste = (event: ClipboardEvent<HTMLTextAreaElement>) => {
    const pasted = pastedFiles(event.clipboardData);
    if (pasted.length === 0) return;
    event.preventDefault();
    staged.add(pasted);
  };

  const chooseBackdrop = (value: Backdrop) => {
    setBackdrop(value);
    try {
      globalThis.localStorage?.setItem(BACKDROP_KEY, value);
    } catch {
      // Storage can be blocked; the choice still holds for this page.
    }
  };

  const showBand = !docked;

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

      <div className="composer-wrap">
        <form
          className={cx("composer", dragging && "composer--drop")}
          aria-label={incognito ? "Incognito message" : "Message"}
          onSubmit={(event) => {
            event.preventDefault();
            send();
          }}
          onKeyDown={(event) => {
            if (!isUploadShortcut(event)) return;
            event.preventDefault();
            openAttach("all");
          }}
          onDragOver={(event) => {
            if (!dragHasFiles(event.dataTransfer?.types)) return;
            event.preventDefault();
            setDragging(true);
          }}
          onDragLeave={(event) => {
            if (!event.currentTarget.contains(event.relatedTarget as Node | null))
              setDragging(false);
          }}
          onDrop={onDrop}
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
              isOff={isAgentOff}
              onTurnOn={onTurnAgentOn}
              onManage={onManageAgents}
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
              </>
            )}
          </div>
          <div className="composer__body">
            {editTarget}
            <ContextChips
              files={files}
              onRemoveFile={staged.remove}
              prisms={prisms}
              onRemovePrism={(id) => setPrisms((list) => list.filter((p) => p.id !== id))}
              designSystem={ctx.designSystem}
              onClearDesignSystem={() => ctx.setDesignSystem(null)}
              toolCount={ctx.toolIds.length}
              onClearTools={ctx.clearTools}
            />
            {api && !incognito ? (
              <AssetChips api={api} picks={assetPicks} onChange={setAssetPicks} />
            ) : null}
            {attachErrors.length > 0 ? (
              <p className="composer__file-error" role="alert">
                {attachErrors.join(" ")}
              </p>
            ) : null}
            <textarea
              ref={inputRef}
              className="composer__input"
              aria-label="Message"
              placeholder={copy.placeholder}
              rows={2}
              value={text}
              onChange={(event) => setText(event.target.value)}
              onPaste={onPaste}
              onKeyDown={(event) => {
                if (event.key === "Enter" && !event.shiftKey) {
                  event.preventDefault();
                  send();
                }
              }}
            />
            <div className="composer__bar">
              <PlusMenu
                incognito={incognito}
                catalog={catalog}
                loading={loading}
                open={openMenu === "plus"}
                onOpenChange={(open) => setOpenMenu(open ? "plus" : null)}
                defaultSub={defaultPlus === "menu" ? null : defaultPlus}
                onUpload={() => openAttach("all")}
                kbIds={activeKbs.map((kb) => kb.id)}
                onToggleKb={(kb) => onToggleKb?.(kb)}
                designSystemId={ctx.designSystem?.id ?? null}
                onPickDesignSystem={ctx.setDesignSystem}
                toolIds={ctx.toolIds}
                onToggleTool={ctx.toggleTool}
                useMemory={ctx.useMemory}
                onToggleMemory={() => ctx.setUseMemory(!ctx.useMemory)}
              />
              <span className="composer__spacer" />
              <ModelPicker value={effectiveModel} onChange={onModelChange} />
              {busy && onStop ? (
                <button
                  type="button"
                  className="composer__send composer__stop"
                  aria-label={stopping ? "Stopping" : "Stop generating"}
                  title={stopping ? "Stopping…" : "Stop generating"}
                  disabled={stopping}
                  onClick={onStop}
                >
                  <span className="composer__stop-ico" aria-hidden="true" />
                </button>
              ) : (
                <button
                  type="submit"
                  className="composer__send"
                  aria-label="Send"
                  disabled={!canSend}
                >
                  <Icon name="arrow-up" size={16} />
                </button>
              )}
            </div>
          </div>
          {dragging ? (
            <div className="composer__dropveil" aria-hidden="true">
              Drop to attach
            </div>
          ) : null}
        </form>
        <AttachModal
          open={attachTab !== null}
          onClose={() => {
            setAttachTab(null);
            requestAnimationFrame(() => inputRef.current?.focus());
          }}
          initialTab={attachTab ?? "all"}
          incognito={incognito}
          catalog={catalog}
          loading={loading}
          files={files}
          api={api}
          prismIds={prisms.map((p) => p.id)}
          kbIds={activeKbs.map((kb) => kb.id)}
          assetApi={api}
          chatId={incognito ? null : chatId}
          project={
            activeProject
              ? {
                  id: activeProject.id,
                  name: activeProject.name,
                  canEdit: Boolean(activeProject.canEdit),
                }
              : null
          }
          assetPicks={assetPicks}
          onAttach={(selection) => {
            staged.replace(selection.files);
            staged.setErrors([]);
            setPrisms(selection.prisms);
            setAssetPicks(selection.assets);
            if (!incognito && onToggleKb) {
              const want = new Set(selection.kbs.map((kb) => kb.id));
              for (const kb of activeKbs) if (!want.has(kb.id)) onToggleKb(kb);
              for (const kb of selection.kbs) {
                if (!activeKbs.some((a) => a.id === kb.id)) onToggleKb(kb);
              }
            }
          }}
        />
        <p className="hints">
          <kbd>Enter</kbd> send <span aria-hidden="true">·</span> <kbd>Shift+Enter</kbd> new line
        </p>
      </div>
    </div>
  );
}
