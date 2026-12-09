import type { OrgUnitRow, ProjectDto, RantaiApi } from "@rantai/api-client";
import { Button, EmptyState, Icon, Modal, SelectMenu } from "@rantai/ui";
import { type FormEvent, useEffect, useState } from "react";
import {
  type OwnershipScope,
  OwnershipTabs,
  filterByOwnership,
} from "../../components/OwnershipTabs";
import { visibilityLabel } from "../projects/projectHelpers";

export interface ProjectForm {
  name: string;
  description: string;
  instructions: string;
  orgUnitId?: string;
}

const EMPTY_FORM: ProjectForm = { name: "", description: "", instructions: "", orgUnitId: "" };

export function formFromProject(p: ProjectDto): ProjectForm {
  return {
    name: p.name,
    description: p.description,
    instructions: p.instructions,
    orgUnitId: p.orgUnitId ?? "",
  };
}

function body(form: ProjectForm) {
  return {
    name: form.name.trim(),
    description: form.description.trim(),
    instructions: form.instructions,
    ...(form.orgUnitId ? { orgUnitId: form.orgUnitId } : {}),
  };
}

export function createProjectFrom(api: RantaiApi, form: ProjectForm): Promise<ProjectDto> {
  return api.createProject(body(form));
}

export function saveProject(api: RantaiApi, id: string, form: ProjectForm): Promise<ProjectDto> {
  const { orgUnitId: _, ...rest } = body(form);
  return api.updateProject(id, rest);
}

/** Newest-first upsert, so a created project lands on top and an edit stays in place. */
export function upsertProject(list: readonly ProjectDto[], p: ProjectDto): ProjectDto[] {
  return list.some((x) => x.id === p.id) ? list.map((x) => (x.id === p.id ? p : x)) : [p, ...list];
}

export function removeProject(list: readonly ProjectDto[], id: string): ProjectDto[] {
  return list.filter((x) => x.id !== id);
}

type Editing = { kind: "new" } | { kind: "edit"; project: ProjectDto } | null;

export interface ProjectsViewProps {
  projects: readonly ProjectDto[];
  /** Without an API the view is read-only (no create, edit or delete). */
  api?: RantaiApi;
  onProjectsChange?: (projects: ProjectDto[]) => void;
  onOpenProject?: (project: ProjectDto) => void;
  onStartChatInProject?: (project: ProjectDto) => void;
  /** Opens a dialog on first render (tests, deep links). */
  initialEditing?: Editing;
  initialScope?: OwnershipScope;
}

/** Projects from `GET /v1/projects`, with create, edit and delete when an API is passed. */
export function ProjectsView({
  projects,
  api,
  onProjectsChange,
  onOpenProject,
  onStartChatInProject,
  initialEditing = null,
  initialScope = "all",
}: ProjectsViewProps) {
  const [list, setList] = useState<ProjectDto[]>(() => [...projects]);
  const [scope, setScope] = useState<OwnershipScope>(initialScope);
  const [query, setQuery] = useState("");
  const [editing, setEditing] = useState<Editing>(initialEditing);
  useEffect(() => setList([...projects]), [projects]);

  const commit = (next: ProjectDto[]) => {
    setList(next);
    onProjectsChange?.(next);
  };
  const canEdit = api !== undefined;
  const needle = query.trim().toLowerCase();
  const scoped = filterByOwnership(list, scope);
  const shown = needle
    ? scoped.filter((p) => `${p.name} ${p.description}`.toLowerCase().includes(needle))
    : scoped;

  return (
    <section className="pj-page" aria-label="Projects">
      <header className="pj-head">
        <h1 className="pj-title">Projects</h1>
        {canEdit ? (
          <Button
            variant="primary"
            icon={<Icon name="plus" size={15} />}
            onClick={() => setEditing({ kind: "new" })}
          >
            New project
          </Button>
        ) : null}
      </header>

      <div className="own-bar">
        <OwnershipTabs value={scope} onChange={setScope} ariaLabel="Filter projects by ownership" />
        <div className="own-bar__right">
          <label className="own-search">
            <Icon name="search" size={14} />
            <input
              type="search"
              placeholder="Search projects"
              aria-label="Search projects"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </label>
        </div>
      </div>

      {list.length === 0 ? (
        <div className="pj-state">
          <EmptyState
            icon="projects"
            title="No projects yet"
            description="Projects keep related chats, files, and instructions together."
            action={
              canEdit ? (
                <Button variant="primary" onClick={() => setEditing({ kind: "new" })}>
                  New project
                </Button>
              ) : undefined
            }
          />
        </div>
      ) : shown.length === 0 ? (
        <div className="pj-state">
          <EmptyState icon="search" title="No matching projects" />
        </div>
      ) : (
        <ul className="pj-grid">
          {shown.map((p) => {
            const clickable = Boolean(onOpenProject) || (canEdit && p.canEdit !== false);
            return (
              <li key={p.id} className="pj-card">
                <button
                  type="button"
                  className="pj-card__main"
                  disabled={!clickable}
                  aria-label={
                    onOpenProject ? `Open ${p.name}` : canEdit ? `Edit ${p.name}` : p.name
                  }
                  onClick={() => {
                    if (onOpenProject) onOpenProject(p);
                    else if (canEdit) setEditing({ kind: "edit", project: p });
                  }}
                >
                  <span className="pj-card__icon" aria-hidden="true">
                    <Icon name="projects" size={16} />
                  </span>
                  <b className="pj-card__name">{p.name}</b>
                  {p.description ? <span className="pj-card__desc">{p.description}</span> : null}
                  <div className="pj-card__meta-row">
                    {p.visibility ? (
                      <span className="pj-card__pill">{visibilityLabel(p)}</span>
                    ) : null}
                    {p.orgUnitId ? <span className="pj-card__pill">Group</span> : null}
                    {p.fileCount ? (
                      <span className="pj-card__pill">
                        {p.fileCount} {p.fileCount === 1 ? "file" : "files"}
                      </span>
                    ) : null}
                    {p.kbCount ? (
                      <span className="pj-card__pill">
                        {p.kbCount} {p.kbCount === 1 ? "KB" : "KBs"}
                      </span>
                    ) : null}
                    {p.instructions ? (
                      <span className="pj-card__meta">Shared instructions</span>
                    ) : null}
                  </div>
                </button>
                {onStartChatInProject ? (
                  <div className="pj-card__foot">
                    <Button variant="primary" size="sm" onClick={() => onStartChatInProject(p)}>
                      New chat in project
                    </Button>
                  </div>
                ) : null}
              </li>
            );
          })}
        </ul>
      )}

      {api && editing ? (
        <ProjectDialog
          api={api}
          editing={editing}
          onClose={() => setEditing(null)}
          onSaved={(p) => {
            commit(upsertProject(list, p));
            setEditing(null);
          }}
          onDeleted={(id) => {
            commit(removeProject(list, id));
            setEditing(null);
          }}
          {...(onStartChatInProject ? { onStartChat: onStartChatInProject } : {})}
        />
      ) : null}
    </section>
  );
}

function ProjectDialog({
  api,
  editing,
  onClose,
  onSaved,
  onDeleted,
  onStartChat,
}: {
  api: RantaiApi;
  editing: NonNullable<Editing>;
  onClose: () => void;
  onSaved: (p: ProjectDto) => void;
  onDeleted: (id: string) => void;
  onStartChat?: (p: ProjectDto) => void;
}) {
  const existing = editing.kind === "edit" ? editing.project : null;
  const [form, setForm] = useState<ProjectForm>(existing ? formFromProject(existing) : EMPTY_FORM);
  const [orgUnits, setOrgUnits] = useState<OrgUnitRow[]>([]);
  const [busy, setBusy] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const set = (key: keyof ProjectForm, value: string) => setForm((f) => ({ ...f, [key]: value }));

  useEffect(() => {
    if (existing) return;
    let cancelled = false;
    void api
      .listAdminOrgUnits()
      .then((res) => {
        if (!cancelled) setOrgUnits(res.data);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [api, existing]);

  const run = <T,>(work: () => Promise<T>, done: (v: T) => void, failure: string) => {
    setBusy(true);
    setError(null);
    work()
      .then(done)
      .catch(() => setError(failure))
      .finally(() => setBusy(false));
  };

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!form.name.trim()) return;
    run(
      () => (existing ? saveProject(api, existing.id, form) : createProjectFrom(api, form)),
      onSaved,
      existing ? "Couldn't save the project." : "Couldn't create the project.",
    );
  };

  return (
    <Modal open onClose={onClose} title={existing ? "Edit project" : "New project"}>
      <form className="cmodal" onSubmit={submit}>
        <label className="cmodal__field">
          <span>Name</span>
          <input
            className="cmodal__input"
            value={form.name}
            onChange={(e) => set("name", e.target.value)}
            placeholder="Q3 launch"
            required
          />
        </label>
        <label className="cmodal__field">
          <span>Description</span>
          <input
            className="cmodal__input"
            value={form.description}
            placeholder="What this project covers"
            onChange={(e) => set("description", e.target.value)}
          />
        </label>
        {!existing && orgUnits.length > 0 ? (
          <div className="cmodal__field">
            <span>Group project (optional)</span>
            <SelectMenu
              ariaLabel="Group project (optional)"
              value={form.orgUnitId ?? ""}
              options={[
                { value: "", label: "Personal project", hint: "Private by default" },
                ...orgUnits.map((ou) => ({
                  value: ou.id,
                  label: ou.name,
                  hint: "Group project",
                })),
              ]}
              onChange={(v) => set("orgUnitId", v)}
            />
          </div>
        ) : null}
        <label className="cmodal__field">
          <span>Instructions</span>
          <div className="cmodal__box">
            <textarea
              className="cmodal__textarea"
              rows={6}
              value={form.instructions}
              onChange={(e) => set("instructions", e.target.value)}
              placeholder="Shared with every chat in this project"
            />
          </div>
        </label>
        {error ? (
          <p className="cmodal__error" role="alert">
            {error}
          </p>
        ) : null}
        <div className="cmodal__actions">
          {existing ? (
            confirmDelete ? (
              <>
                <span className="pj-muted">Delete this project?</span>
                <Button
                  variant="danger"
                  size="sm"
                  disabled={busy}
                  onClick={() =>
                    run(
                      () => api.deleteProject(existing.id),
                      () => onDeleted(existing.id),
                      "Couldn't delete the project.",
                    )
                  }
                >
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
          {existing && onStartChat ? (
            <Button size="sm" onClick={() => onStartChat(existing)}>
              New chat in project
            </Button>
          ) : null}
          <Button type="submit" variant="primary" size="sm" disabled={busy || !form.name.trim()}>
            {existing ? "Save" : "Create"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}
