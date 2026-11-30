import type { ChatSessionDto, ProjectDetailDto, ProjectDto, RantaiApi } from "@rantai/api-client";
import { Button, Modal } from "@rantai/ui";
import { type FormEvent, useEffect, useState } from "react";
import { formatShortDate } from "./projectHelpers";

export function ProjectEditDetailsModal({
  api,
  project,
  onClose,
  onSaved,
  onDeleted,
}: {
  api: RantaiApi;
  project: ProjectDetailDto;
  onClose: () => void;
  onSaved: (p: ProjectDto) => void;
  onDeleted: (id: string) => void;
}) {
  const [name, setName] = useState(project.name);
  const [description, setDescription] = useState(project.description);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (!name.trim()) return;
    setBusy(true);
    setError(null);
    try {
      const updated = await api.updateProject(project.id, {
        name: name.trim(),
        description: description.trim(),
      });
      onSaved(updated);
    } catch {
      setError("Couldn't save project details.");
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.deleteProject(project.id);
      onDeleted(project.id);
    } catch {
      setError("Couldn't delete project.");
      setBusy(false);
    }
  };

  return (
    <Modal open onClose={onClose} title="Edit project details">
      <form className="cmodal" onSubmit={(e) => void submit(e)}>
        <label className="cmodal__field">
          <span>Name</span>
          <input
            className="cmodal__input"
            value={name}
            onChange={(e) => setName(e.target.value)}
            required
          />
        </label>
        <label className="cmodal__field">
          <span>Description</span>
          <input
            className="cmodal__input"
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            placeholder="What this project covers"
          />
        </label>
        {error ? (
          <p className="cmodal__error" role="alert">
            {error}
          </p>
        ) : null}
        <div className="cmodal__actions">
          {project.canManageAccess ? (
            confirmDelete ? (
              <>
                <span className="pj-muted">Delete project?</span>
                <Button variant="danger" size="sm" disabled={busy} onClick={() => void remove()}>
                  Delete
                </Button>
                <Button size="sm" onClick={() => setConfirmDelete(false)}>
                  Keep
                </Button>
              </>
            ) : (
              <Button variant="ghost" size="sm" onClick={() => setConfirmDelete(true)}>
                Delete
              </Button>
            )
          ) : null}
          <span className="cmodal__spacer" />
          <Button variant="ghost" size="sm" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="primary" size="sm" type="submit" disabled={busy || !name.trim()}>
            Save
          </Button>
        </div>
      </form>
    </Modal>
  );
}

export function MoveChatModal({
  api,
  projectId,
  projectName,
  onClose,
  onMoved,
}: {
  api: RantaiApi;
  projectId: string;
  projectName: string;
  onClose: () => void;
  onMoved: () => void;
}) {
  const [chats, setChats] = useState<ChatSessionDto[]>([]);
  const [query, setQuery] = useState("");
  const [loading, setLoading] = useState(true);
  const [busyId, setBusyId] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    void api
      .listChats(undefined, undefined, query || undefined)
      .then((res) => {
        if (!cancelled) {
          setChats(res.data.filter((c) => c.projectId !== projectId && !c.isIncognito));
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, projectId, query]);

  const move = async (chatId: string) => {
    setBusyId(chatId);
    try {
      await api.moveChatProject(chatId, projectId);
      onMoved();
    } finally {
      setBusyId(null);
    }
  };

  return (
    <Modal open onClose={onClose} title={`Move a chat into ${projectName}`}>
      <div className="cmodal">
        <input
          className="cmodal__input"
          type="search"
          aria-label="Search chats to move"
          placeholder="Search your chats…"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
        {loading ? (
          <p className="pj-muted">Loading chats…</p>
        ) : chats.length === 0 ? (
          <p className="pj-muted">No other chats available to move.</p>
        ) : (
          <div className="pw-share-list" style={{ maxHeight: 280, overflowY: "auto" }}>
            {chats.map((c) => (
              <div key={c.id} className="pw-share-row">
                <div className="pw-share-row__text">
                  <span className="pw-share-row__name">{c.title}</span>
                  <span className="pw-share-row__sub">{formatShortDate(c.updatedAt)}</span>
                </div>
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={busyId === c.id}
                  onClick={() => void move(c.id)}
                >
                  Move
                </Button>
              </div>
            ))}
          </div>
        )}
      </div>
    </Modal>
  );
}
