import type { ChatSessionDto, ProjectDetailDto, ProjectDto, RantaiApi } from "@rantai/api-client";
import { Button, EmptyState, Icon } from "@rantai/ui";
import { type KeyboardEvent, useCallback, useEffect, useRef, useState } from "react";
import { ProjectContextModal } from "./ProjectContextModal";
import { MoveChatModal, ProjectEditDetailsModal } from "./ProjectDialogs";
import { ProjectInstructionsModal } from "./ProjectInstructionsModal";
import { ProjectMemoryModal } from "./ProjectMemoryModal";
import { ProjectShareModal } from "./ProjectShareModal";
import { formatShortDate, projectContextSummary, visibilityLabel } from "./projectHelpers";

export interface ProjectWorkspaceProps {
  api: RantaiApi;
  projectId: string;
  onBack: () => void;
  onOpenChat: (chatId: string) => void;
  onStartChat: (project: ProjectDto, initialPrompt: string) => void;
  onProjectUpdated?: (project: ProjectDto) => void;
  onProjectDeleted?: (projectId: string) => void;
  onOpenAccountMemory?: () => void;
  onOpenAccountSettings?: () => void;
}

type ActiveModal = null | "instructions" | "context" | "memory" | "share" | "edit" | "move-chat";

function mergeDetail(prev: ProjectDetailDto | null, updated: ProjectDto): ProjectDetailDto | null {
  if (!prev) return prev;
  return {
    ...prev,
    name: updated.name,
    description: updated.description,
    instructions: updated.instructions,
    useAccountMemory: updated.useAccountMemory ?? prev.useAccountMemory,
    updatedAt: updated.updatedAt,
    visibility: updated.visibility ?? prev.visibility,
  };
}

/** Claude-style dedicated Project Workspace (`/projects/:id`), intentionally without Scheduled. */
export function ProjectWorkspace({
  api,
  projectId,
  onBack,
  onOpenChat,
  onStartChat,
  onProjectUpdated,
  onProjectDeleted,
  onOpenAccountMemory,
  onOpenAccountSettings,
}: ProjectWorkspaceProps) {
  const [project, setProject] = useState<ProjectDetailDto | null>(null);
  const [chats, setChats] = useState<ChatSessionDto[]>([]);
  const [loading, setLoading] = useState(true);
  const [notFound, setNotFound] = useState(false);
  const [draft, setDraft] = useState("");
  const [chatQuery, setChatQuery] = useState("");
  const [modal, setModal] = useState<ActiveModal>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const onProjectUpdatedRef = useRef(onProjectUpdated);
  onProjectUpdatedRef.current = onProjectUpdated;

  const loadDetail = useCallback(
    async (notifyParent = false) => {
      try {
        const detail = await api.getProject(projectId);
        setProject(detail);
        setNotFound(false);
        if (notifyParent) onProjectUpdatedRef.current?.(detail);
      } catch {
        setNotFound(true);
      } finally {
        setLoading(false);
      }
    },
    [api, projectId],
  );

  const loadChats = useCallback(
    async (q = chatQuery) => {
      try {
        const res = await api.listChats(undefined, projectId, q || undefined);
        setChats(res.data);
      } catch {
        setChats([]);
      }
    },
    [api, projectId, chatQuery],
  );

  useEffect(() => {
    setLoading(true);
    setProject(null);
    void loadDetail(false);
  }, [loadDetail]);

  useEffect(() => {
    const timer = setTimeout(
      () => {
        void loadChats(chatQuery);
      },
      chatQuery ? 160 : 0,
    );
    return () => clearTimeout(timer);
  }, [chatQuery, loadChats]);

  const submitPrompt = () => {
    const text = draft.trim();
    if (!text || !project) return;
    setDraft("");
    onStartChat(project, text);
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      submitPrompt();
    }
  };

  const removeChatFromProject = async (chatId: string) => {
    try {
      await api.moveChatProject(chatId, null);
      setChats((prev) => prev.filter((c) => c.id !== chatId));
    } catch {
      // Keep row if move fails
    }
  };

  if (loading) {
    return (
      <section className="pw-page" aria-label="Project workspace">
        <p className="pj-muted">Loading project…</p>
      </section>
    );
  }

  if (notFound || !project) {
    return (
      <section className="pw-page" aria-label="Project workspace">
        <EmptyState
          icon="projects"
          title="Project not found"
          description="This project may have been deleted or your access was revoked."
          action={
            <Button variant="primary" onClick={onBack}>
              Back to Projects
            </Button>
          }
        />
      </section>
    );
  }

  const contextSub = projectContextSummary(project);

  return (
    <section className="pw-page" aria-label={`Project ${project.name}`}>
      <button type="button" className="pw-crumb" onClick={onBack}>
        <Icon name="chevron-left" size={15} />
        <span>Projects</span>
      </button>

      <div className="pw-grid">
        <div className="pw-main">
          <header className="pw-head">
            <div className="pw-head__titles">
              <h1 className="pw-title">{project.name}</h1>
              {project.description ? <p className="pw-desc">{project.description}</p> : null}
            </div>
            <div className="pw-head__actions">
              {project.canManageAccess ? (
                <Button
                  variant="secondary"
                  size="sm"
                  icon={<Icon name="users" size={14} />}
                  onClick={() => setModal("share")}
                >
                  Share
                </Button>
              ) : null}
              {project.canEdit ? (
                <div className="pw-menu-wrap">
                  <button
                    type="button"
                    className="pw-icon-btn"
                    aria-label="Project options"
                    aria-haspopup="menu"
                    aria-expanded={menuOpen}
                    onClick={() => setMenuOpen((v) => !v)}
                  >
                    <Icon name="more" size={17} />
                  </button>
                  {menuOpen ? (
                    <div className="pw-menu" role="menu" aria-label="Project actions">
                      <button
                        type="button"
                        role="menuitem"
                        className="pw-menu__item"
                        onClick={() => {
                          setMenuOpen(false);
                          setModal("edit");
                        }}
                      >
                        <span className="pw-menu__left">
                          <Icon name="pencil" size={14} />
                          Edit project details
                        </span>
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        className="pw-menu__item"
                        onClick={() => {
                          setMenuOpen(false);
                          setModal("move-chat");
                        }}
                      >
                        <span className="pw-menu__left">
                          <Icon name="plus" size={14} />
                          Move existing chat here
                        </span>
                      </button>
                    </div>
                  ) : null}
                </div>
              ) : null}
            </div>
          </header>

          <form
            className="pw-composer"
            onSubmit={(e) => {
              e.preventDefault();
              submitPrompt();
            }}
          >
            <textarea
              className="pw-composer__input"
              aria-label={`New chat in ${project.name}`}
              placeholder={`New chat in ${project.name}`}
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={handleKeyDown}
            />
            <div className="pw-composer__foot">
              <span className="pw-composer__hint">
                Uses project instructions{contextSub ? ` · ${contextSub}` : ""}
              </span>
              <button
                type="submit"
                className="pw-composer__send"
                aria-label="Start chat in project"
                disabled={!draft.trim()}
              >
                <Icon name="arrow-up" size={16} />
              </button>
            </div>
          </form>

          <section className="pw-recents" aria-label="Project chats">
            <div className="pw-recents__head">
              <h2 className="pw-recents__label">Recents</h2>
              <div className="pw-recents__tools">
                <label className="pw-recents__search">
                  <Icon name="search" size={13} />
                  <input
                    type="search"
                    aria-label="Search chats in project"
                    placeholder="Filter chats"
                    value={chatQuery}
                    onChange={(e) => setChatQuery(e.target.value)}
                  />
                </label>
                <Button variant="ghost" size="sm" onClick={() => setModal("move-chat")}>
                  Move chat
                </Button>
              </div>
            </div>

            {chats.length === 0 ? (
              <p className="pw-empty-note">
                {chatQuery.trim()
                  ? "No chats match that filter."
                  : "No chats in this project yet. Start a conversation above or move an existing chat here."}
              </p>
            ) : (
              <ul className="pw-chat-list">
                {chats.map((chat) => (
                  <li key={chat.id} className="pw-chat-row">
                    <button
                      type="button"
                      className="pw-chat-row__btn"
                      onClick={() => onOpenChat(chat.id)}
                    >
                      <span className="pw-chat-row__title">{chat.title}</span>
                      <span className="pw-chat-row__date">{formatShortDate(chat.updatedAt)}</span>
                    </button>
                    <button
                      type="button"
                      className="pw-chat-row__remove"
                      aria-label={`Remove ${chat.title} from project`}
                      title="Remove from project"
                      onClick={() => void removeChatFromProject(chat.id)}
                    >
                      <Icon name="x" size={14} />
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </section>
        </div>

        <aside className="pw-rail" aria-label="Project resources">
          <button type="button" className="pw-rail__row" onClick={() => setModal("instructions")}>
            <span className="pw-rail__left">
              <Icon name="sliders" size={17} />
              <span>Instructions</span>
            </span>
            <span className="pw-rail__action">{project.canEdit ? "Edit" : "View"}</span>
          </button>

          <button type="button" className="pw-rail__row" onClick={() => setModal("context")}>
            <span className="pw-rail__left">
              <Icon name="doc" size={17} />
              <span>Context</span>
              {contextSub ? <span className="pw-rail__sub">{contextSub}</span> : null}
            </span>
            <span className="pw-rail__action">{project.canEdit ? "Add" : "View"}</span>
          </button>

          <button type="button" className="pw-rail__row" onClick={() => setModal("memory")}>
            <span className="pw-rail__left">
              <Icon name="brain" size={17} />
              <span>Memory</span>
            </span>
            <span className="pw-rail__action">View</span>
          </button>

          <button
            type="button"
            className="pw-rail__vis"
            onClick={() => setModal("share")}
            aria-label="Project visibility and sharing"
          >
            <Icon name={project.visibility === "private" ? "lock" : "users"} size={14} />
            <span>{visibilityLabel(project)}</span>
            {project.orgUnitName ? (
              <span className="pw-rail__group">{project.orgUnitName}</span>
            ) : null}
          </button>
        </aside>
      </div>

      {modal === "instructions" ? (
        <ProjectInstructionsModal
          api={api}
          project={project}
          onClose={() => setModal(null)}
          onSaved={(updated) => {
            setProject((prev) => mergeDetail(prev, updated));
            onProjectUpdated?.(updated);
          }}
          {...(onOpenAccountSettings ? { onOpenAccountSettings } : {})}
        />
      ) : null}

      {modal === "context" ? (
        <ProjectContextModal
          api={api}
          project={project}
          onClose={() => setModal(null)}
          onChanged={() => void loadDetail(true)}
        />
      ) : null}

      {modal === "memory" ? (
        <ProjectMemoryModal
          api={api}
          project={project}
          onClose={() => setModal(null)}
          onUpdated={(updated) => {
            setProject((prev) => mergeDetail(prev, updated));
            onProjectUpdated?.(updated);
          }}
          {...(onOpenAccountMemory ? { onViewAccountMemory: onOpenAccountMemory } : {})}
        />
      ) : null}

      {modal === "share" ? (
        <ProjectShareModal
          api={api}
          project={project}
          onClose={() => setModal(null)}
          onChanged={() => void loadDetail(true)}
        />
      ) : null}

      {modal === "edit" ? (
        <ProjectEditDetailsModal
          api={api}
          project={project}
          onClose={() => setModal(null)}
          onSaved={(updated) => {
            setProject((prev) => mergeDetail(prev, updated));
            onProjectUpdated?.(updated);
            setModal(null);
          }}
          onDeleted={(id) => {
            onProjectDeleted?.(id);
            onBack();
          }}
        />
      ) : null}

      {modal === "move-chat" ? (
        <MoveChatModal
          api={api}
          projectId={project.id}
          projectName={project.name}
          onClose={() => setModal(null)}
          onMoved={() => {
            setModal(null);
            void loadChats(chatQuery);
          }}
        />
      ) : null}
    </section>
  );
}
