import type {
  KbDto,
  ProjectDetailDto,
  ProjectFileDto,
  ProjectKbDto,
  RantaiApi,
} from "@rantai/api-client";
import { Button, EmptyState, Icon, Modal } from "@rantai/ui";
import { type ChangeEvent, type FormEvent, useCallback, useEffect, useRef, useState } from "react";
import { ProjectKbSubpanel, ProjectTextSubpanel } from "./ProjectContextPanels";
import {
  PROJECT_FILE_ACCEPT,
  formatBytes,
  formatShortDate,
  refusedLines,
  uploadProjectFiles,
} from "./projectHelpers";

export interface ProjectContextModalProps {
  api: RantaiApi;
  project: ProjectDetailDto;
  onClose: () => void;
  onChanged: () => void;
}

type SubPanel = null | "text" | "kb";

/** Claude-style Context modal: project files, text notes, linked KBs, and capacity meter. */
export function ProjectContextModal({
  api,
  project,
  onClose,
  onChanged,
}: ProjectContextModalProps) {
  const [files, setFiles] = useState<ProjectFileDto[]>([]);
  const [kbs, setKbs] = useState<ProjectKbDto[]>([]);
  const [allKbs, setAllKbs] = useState<KbDto[]>([]);
  const [capacityPercent, setCapacityPercent] = useState(0);
  const [loading, setLoading] = useState(true);
  const [searchOpen, setSearchOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [selecting, setSelecting] = useState(false);
  const [selectedIds, setSelectedIds] = useState<ReadonlySet<string>>(new Set());
  const [menuOpen, setMenuOpen] = useState(false);
  const [uploadSubOpen, setUploadSubOpen] = useState(false);
  const [subPanel, setSubPanel] = useState<SubPanel>(null);
  const [textTitle, setTextTitle] = useState("");
  const [textBody, setTextBody] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [refused, setRefused] = useState<readonly string[]>([]);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const folderInputRef = useRef<HTMLInputElement>(null);

  const loadAll = useCallback(
    async (showLoading = false) => {
      if (showLoading) setLoading(true);
      try {
        const [fileRes, kbRes] = await Promise.all([
          api.listProjectFiles(project.id),
          api.listProjectKbs(project.id),
        ]);
        setFiles(fileRes.data);
        setCapacityPercent(fileRes.capacityPercent);
        setKbs(kbRes.data);
      } catch {
        setError("Couldn't load project context.");
      } finally {
        setLoading(false);
      }
    },
    [api, project.id],
  );

  useEffect(() => {
    void loadAll(true);
  }, [loadAll]);

  // Attach non-standard webkitdirectory attribute imperatively so TS stays clean.
  useEffect(() => {
    const el = folderInputRef.current;
    if (el) {
      el.setAttribute("webkitdirectory", "");
      el.setAttribute("directory", "");
    }
  }, []);

  const uploadBatch = async (list: FileList | null) => {
    if (!list || list.length === 0 || !project.canEdit) return;
    setBusy(true);
    setError(null);
    setRefused([]);
    try {
      setRefused(await uploadProjectFiles(api, project.id, Array.from(list)));
    } catch {
      setError("Couldn't upload all files. Try again.");
    } finally {
      // Also after a failure: the files before it are in.
      await loadAll();
      onChanged();
      setBusy(false);
      if (fileInputRef.current) fileInputRef.current.value = "";
      if (folderInputRef.current) folderInputRef.current.value = "";
    }
  };

  const handleFileChange = (e: ChangeEvent<HTMLInputElement>) => {
    setMenuOpen(false);
    setUploadSubOpen(false);
    void uploadBatch(e.target.files);
  };

  const saveText = async (e: FormEvent) => {
    e.preventDefault();
    if (!textTitle.trim() || !textBody.trim()) return;
    setBusy(true);
    setError(null);
    try {
      await api.createProjectText(project.id, { title: textTitle.trim(), content: textBody });
      setTextTitle("");
      setTextBody("");
      setSubPanel(null);
      await loadAll();
      onChanged();
    } catch {
      setError("Couldn't save text content.");
    } finally {
      setBusy(false);
    }
  };

  const openKbPicker = async () => {
    setMenuOpen(false);
    setSubPanel("kb");
    setError(null);
    try {
      const res = await api.listKbs();
      setAllKbs(res.data);
    } catch {
      setError("Couldn't load Knowledge Bases.");
    }
  };

  const linkKb = async (kbId: string) => {
    setBusy(true);
    setError(null);
    try {
      await api.linkProjectKb(project.id, { kbId });
      await loadAll();
      onChanged();
    } catch {
      setError("Couldn't link Knowledge Base.");
    } finally {
      setBusy(false);
    }
  };

  const unlinkKb = async (kbId: string) => {
    setBusy(true);
    setError(null);
    try {
      await api.unlinkProjectKb(project.id, kbId);
      await loadAll();
      onChanged();
    } catch {
      setError("Couldn't unlink Knowledge Base.");
    } finally {
      setBusy(false);
    }
  };

  const deleteFile = async (fileId: string) => {
    setBusy(true);
    setError(null);
    try {
      await api.deleteProjectFile(project.id, fileId);
      await loadAll();
      onChanged();
    } catch {
      setError("Couldn't remove context item.");
    } finally {
      setBusy(false);
    }
  };

  const deleteSelected = async () => {
    if (selectedIds.size === 0) return;
    setBusy(true);
    setError(null);
    try {
      await Promise.all(Array.from(selectedIds).map((id) => api.deleteProjectFile(project.id, id)));
      setSelectedIds(new Set());
      setSelecting(false);
      await loadAll();
      onChanged();
    } catch {
      setError("Couldn't remove selected items.");
    } finally {
      setBusy(false);
    }
  };

  const toggleSelect = (id: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const needle = query.trim().toLowerCase();
  const visibleFiles = needle
    ? files.filter((f) => f.filename.toLowerCase().includes(needle))
    : files;
  const visibleKbs = needle ? kbs.filter((k) => k.name.toLowerCase().includes(needle)) : kbs;
  const linkedKbIds = new Set(kbs.map((k) => k.id));
  const availableKbs = allKbs.filter((k) => !linkedKbIds.has(k.id));

  return (
    <Modal open onClose={onClose} title="Context" className="pw-modal">
      <div className="pw-ctx">
        <div className="pw-ctx__bar">
          {searchOpen ? (
            <label className="pw-recents__search">
              <Icon name="search" size={14} />
              <input
                type="search"
                aria-label="Search project context"
                placeholder="Search files & KBs"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
              />
            </label>
          ) : (
            <span className="pj-muted">
              Files, notes, and Knowledge Bases shared with every chat in {project.name}.
            </span>
          )}
          <div className="pw-ctx__tools">
            <button
              type="button"
              className="pw-icon-btn"
              aria-label="Search context"
              aria-pressed={searchOpen}
              onClick={() => {
                setSearchOpen((v) => !v);
                if (searchOpen) setQuery("");
              }}
            >
              <Icon name="search" size={16} />
            </button>
            {project.canEdit && files.length > 0 ? (
              selecting ? (
                <>
                  <Button
                    variant="danger"
                    size="sm"
                    disabled={busy || selectedIds.size === 0}
                    onClick={() => void deleteSelected()}
                  >
                    Remove ({selectedIds.size})
                  </Button>
                  <Button
                    variant="ghost"
                    size="sm"
                    onClick={() => {
                      setSelecting(false);
                      setSelectedIds(new Set());
                    }}
                  >
                    Done
                  </Button>
                </>
              ) : (
                <Button variant="ghost" size="sm" onClick={() => setSelecting(true)}>
                  Select
                </Button>
              )
            ) : null}
            {project.canEdit ? (
              <div className="pw-menu-wrap">
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={busy}
                  aria-haspopup="menu"
                  aria-expanded={menuOpen}
                  onClick={() => {
                    setMenuOpen((v) => !v);
                    setUploadSubOpen(false);
                  }}
                >
                  Add
                </Button>
                {menuOpen ? (
                  <div className="pw-menu" role="menu" aria-label="Add project context">
                    <button
                      type="button"
                      role="menuitem"
                      className="pw-menu__item"
                      onClick={() => setUploadSubOpen((v) => !v)}
                    >
                      <span className="pw-menu__left">
                        <Icon name="doc" size={15} />
                        Upload from device
                      </span>
                      <Icon name="chevron-right" size={14} />
                    </button>
                    {uploadSubOpen ? (
                      <div className="pw-menu__sub">
                        <button
                          type="button"
                          role="menuitem"
                          className="pw-menu__item"
                          onClick={() => fileInputRef.current?.click()}
                        >
                          Files
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          className="pw-menu__item"
                          onClick={() => folderInputRef.current?.click()}
                        >
                          Folder
                        </button>
                      </div>
                    ) : null}
                    <button
                      type="button"
                      role="menuitem"
                      className="pw-menu__item"
                      onClick={() => {
                        setMenuOpen(false);
                        setSubPanel("text");
                      }}
                    >
                      <span className="pw-menu__left">
                        <Icon name="pencil" size={15} />
                        Add text content
                      </span>
                    </button>
                    <div className="pw-menu__sep" />
                    <button
                      type="button"
                      role="menuitem"
                      className="pw-menu__item"
                      onClick={() => void openKbPicker()}
                    >
                      <span className="pw-menu__left">
                        <Icon name="folder" size={15} />
                        Link Knowledge Base
                      </span>
                    </button>
                  </div>
                ) : null}
              </div>
            ) : null}
          </div>
        </div>

        <input
          ref={fileInputRef}
          type="file"
          accept={PROJECT_FILE_ACCEPT}
          multiple
          hidden
          onChange={handleFileChange}
        />
        <input ref={folderInputRef} type="file" multiple hidden onChange={handleFileChange} />

        {subPanel === "text" ? (
          <ProjectTextSubpanel
            title={textTitle}
            body={textBody}
            busy={busy}
            onTitleChange={setTextTitle}
            onBodyChange={setTextBody}
            onCancel={() => setSubPanel(null)}
            onSubmit={(e) => void saveText(e)}
          />
        ) : null}

        {subPanel === "kb" ? (
          <ProjectKbSubpanel
            availableKbs={availableKbs}
            busy={busy}
            onClose={() => setSubPanel(null)}
            onLink={(kbId) => void linkKb(kbId)}
          />
        ) : null}

        {error ? (
          <p className="cmodal__error" role="alert">
            {error}
          </p>
        ) : null}

        {refused.length > 0 ? (
          <div className="cmodal__error" role="alert">
            {refused.length === 1
              ? "1 file wasn't added."
              : `${refused.length} files weren't added.`}
            <ul className="pw-ctx__refused">
              {refusedLines(refused).map((line) => (
                <li key={line}>{line}</li>
              ))}
            </ul>
          </div>
        ) : null}

        <div className="pw-ctx__table-wrap">
          {loading ? (
            <p className="pj-muted">Loading project context…</p>
          ) : visibleFiles.length === 0 && visibleKbs.length === 0 ? (
            <EmptyState
              icon="doc"
              title={needle ? "No matching context" : "No context added yet"}
              description={
                needle
                  ? "Try a different search term."
                  : "Upload files, paste text notes, or link a Knowledge Base so every chat here stays grounded."
              }
            />
          ) : (
            <table className="pw-ctx__table">
              <thead>
                <tr>
                  {selecting ? <th style={{ width: 32 }} aria-label="Select" /> : null}
                  <th>Name</th>
                  <th>Size</th>
                  <th>Details</th>
                  <th aria-label="Actions" />
                </tr>
              </thead>
              <tbody>
                {visibleFiles.map((file) => (
                  <tr key={file.id} className="pw-ctx__row">
                    {selecting ? (
                      <td>
                        <input
                          type="checkbox"
                          aria-label={`Select ${file.filename}`}
                          checked={selectedIds.has(file.id)}
                          onChange={() => toggleSelect(file.id)}
                        />
                      </td>
                    ) : null}
                    <td>
                      <div className="pw-ctx__name">
                        <Icon name="doc" size={16} />
                        <span title={file.filename}>{file.filename}</span>
                        {file.sourceKind === "text" ? (
                          <span className="pw-ctx__badge">Text</span>
                        ) : null}
                      </div>
                    </td>
                    <td className="pw-ctx__meta">{formatBytes(file.sizeBytes)}</td>
                    <td className="pw-ctx__meta">{formatShortDate(file.createdAt)}</td>
                    <td>
                      <div className="pw-ctx__acts">
                        <a
                          className="pw-icon-btn"
                          href={api.projectFileContentUrl(project.id, file.id)}
                          target="_blank"
                          rel="noreferrer"
                          aria-label={`Open ${file.filename}`}
                          title="Download / view"
                        >
                          <Icon name="external" size={14} />
                        </a>
                        {project.canEdit ? (
                          <button
                            type="button"
                            className="pw-icon-btn pw-icon-btn--danger"
                            aria-label={`Remove ${file.filename}`}
                            title="Remove"
                            disabled={busy}
                            onClick={() => void deleteFile(file.id)}
                          >
                            <Icon name="trash" size={14} />
                          </button>
                        ) : null}
                      </div>
                    </td>
                  </tr>
                ))}
                {visibleKbs.map((kb) => (
                  <tr key={kb.id} className="pw-ctx__row">
                    {selecting ? <td /> : null}
                    <td>
                      <div className="pw-ctx__name">
                        <Icon name="folder" size={16} />
                        <span title={kb.name}>{kb.name}</span>
                        <span className="pw-ctx__badge">KB</span>
                      </div>
                    </td>
                    <td className="pw-ctx__meta">Knowledge Base</td>
                    <td className="pw-ctx__meta">{formatShortDate(kb.linkedAt)}</td>
                    <td>
                      <div className="pw-ctx__acts">
                        {project.canEdit ? (
                          <button
                            type="button"
                            className="pw-icon-btn pw-icon-btn--danger"
                            aria-label={`Unlink ${kb.name}`}
                            title="Unlink Knowledge Base"
                            disabled={busy}
                            onClick={() => void unlinkKb(kb.id)}
                          >
                            <Icon name="trash" size={14} />
                          </button>
                        ) : null}
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>

        <div className="pw-capacity">
          <div className="pw-capacity__track" aria-hidden="true">
            <div
              className="pw-capacity__fill"
              style={{
                width: `${Math.min(100, Math.max(files.length > 0 ? 3 : 0, capacityPercent))}%`,
              }}
            />
          </div>
          <span className="pw-capacity__text">
            {files.length} {files.length === 1 ? "file" : "files"}
            {kbs.length > 0 ? ` · ${kbs.length} ${kbs.length === 1 ? "KB" : "KBs"}` : ""} ·{" "}
            {capacityPercent}% of project capacity used
          </span>
        </div>
      </div>
    </Modal>
  );
}
