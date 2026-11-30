import type { MemoryDto, ProjectDetailDto, ProjectDto, RantaiApi } from "@rantai/api-client";
import { EmptyState, Modal } from "@rantai/ui";
import { useEffect, useState } from "react";
import { formatShortDate } from "./projectHelpers";

export interface ProjectMemoryModalProps {
  api: RantaiApi;
  project: ProjectDetailDto;
  onClose: () => void;
  onUpdated: (updated: ProjectDto) => void;
  onViewAccountMemory?: () => void;
}

/** Claude-style Project Memory modal: caller's project-scoped memories + Use account memory toggle. */
export function ProjectMemoryModal({
  api,
  project,
  onClose,
  onUpdated,
  onViewAccountMemory,
}: ProjectMemoryModalProps) {
  const [items, setItems] = useState<MemoryDto[]>([]);
  const [loading, setLoading] = useState(true);
  const [useAccountMemory, setUseAccountMemory] = useState(project.useAccountMemory);
  const [toggling, setToggling] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    void api
      .listMemories({ projectId: project.id, limit: 50 })
      .then((page) => {
        if (!cancelled) setItems(page.data);
      })
      .catch(() => {
        if (!cancelled) setError("Couldn't load project memory.");
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, project.id]);

  const toggleAccountMemory = async () => {
    if (!project.canEdit || toggling) return;
    const next = !useAccountMemory;
    setUseAccountMemory(next);
    setToggling(true);
    setError(null);
    try {
      const updated = await api.updateProject(project.id, { useAccountMemory: next });
      onUpdated(updated);
    } catch {
      setUseAccountMemory(!next);
      setError("Couldn't update memory setting.");
    } finally {
      setToggling(false);
    }
  };

  return (
    <Modal open onClose={onClose} title="Memory" className="pw-modal">
      {loading ? (
        <p className="pj-muted">Loading project memories…</p>
      ) : items.length === 0 ? (
        <EmptyState
          icon="brain"
          title="No project memories yet"
          description="As you chat in this project, personal notes and preferences learned here will appear in this list."
        />
      ) : (
        <ul className="pw-mem-list" aria-label="Project memories">
          {items.map((m) => (
            <li key={m.id} className="pw-mem-row">
              <span className="pw-mem-row__title">{m.title || "Note"}</span>
              <span className="pw-mem-row__summary">{m.content}</span>
              <span className="pw-mem-row__date">Updated {formatShortDate(m.updatedAt)}</span>
            </li>
          ))}
        </ul>
      )}

      {error ? (
        <p className="cmodal__error" role="alert">
          {error}
        </p>
      ) : null}

      <div className="pw-mem-foot">
        <div className="pw-mem-foot__copy">
          <span className="pw-mem-foot__title">Use account memory</span>
          <span className="pw-mem-foot__desc">
            Allow RantAI to use your account memory alongside this project&apos;s chats.
          </span>
          {onViewAccountMemory ? (
            <span>
              <button
                type="button"
                className="pw-modal-link"
                onClick={() => {
                  onClose();
                  onViewAccountMemory();
                }}
              >
                View account memory
              </button>
            </span>
          ) : null}
        </div>
        <button
          type="button"
          role="switch"
          className="pw-switch"
          aria-checked={useAccountMemory}
          aria-label="Use account memory"
          disabled={!project.canEdit || toggling}
          onClick={() => void toggleAccountMemory()}
        >
          <span className="pw-switch__thumb" />
        </button>
      </div>
    </Modal>
  );
}
