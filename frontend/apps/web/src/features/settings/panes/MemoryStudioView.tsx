import type { MemoryCommandPreviewResponse, MemoryDto, MemorySection } from "@rantai/api-client";
import { Badge, Button, Icon, cx } from "@rantai/ui";
import { useEffect, useMemo, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureCopy, failureOf, useResource } from "../../../lib/resource";
import { LiveNote } from "../Row";
import {
  MEMORY_SECTIONS,
  addMemory,
  editMemory,
  formatUpdatedShort,
  groupMemories,
  removeMemory,
  sendMemoryCommand,
} from "../personalization";

interface CardDraft {
  id: string | null;
  section: MemorySection;
  projectId: string | null;
  title: string;
  summary: string;
  content: string;
  pinned: boolean;
}

const EMPTY_DRAFT: CardDraft = {
  id: null,
  section: "topics",
  projectId: null,
  title: "",
  summary: "",
  content: "",
  pinned: false,
};

function MemoryRow({
  item,
  onEdit,
  onDelete,
  busy,
}: {
  item: MemoryDto;
  onEdit: (m: MemoryDto) => void;
  onDelete: (id: string) => void;
  busy: boolean;
}) {
  return (
    <div className="mem-row">
      <button type="button" className="mem-row__main" onClick={() => onEdit(item)}>
        <span className="mem-row__title">
          {item.title}
          {item.pinned ? (
            <Badge tone="neutral" className="mem-row__pin">
              Pinned
            </Badge>
          ) : null}
        </span>
        <span className="mem-row__summary">{item.summary || item.content}</span>
        <span className="mem-row__date">{formatUpdatedShort(item.updatedAt)}</span>
      </button>
      <div className="mem-row__actions">
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          disabled={busy}
          aria-label={`Edit ${item.title}`}
          icon={<Icon name="pencil" size={14} />}
          onClick={() => onEdit(item)}
        />
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          disabled={busy}
          aria-label={`Delete ${item.title}`}
          icon={<Icon name="trash" size={14} />}
          onClick={() => onDelete(item.id)}
        />
      </div>
    </div>
  );
}

export interface MemoryStudioViewProps {
  api: RantaiApi;
  enabled: boolean;
  onBack: () => void;
  /** Optional pre-seeded items for SSR/unit tests. */
  initialItems?: MemoryDto[];
}

/**
 * Full Claude-parity structured memory browser & editor:
 * `← Personalization / RantAI's memory` with 5 sections (`You`, `Topics`, `Areas`, `People`,
 * collapsible `Projects`), inline Markdown card editor, and natural-language command bar.
 */
export function MemoryStudioView({ api, enabled, onBack, initialItems }: MemoryStudioViewProps) {
  const [resource, reload] = useResource(
    () =>
      initialItems
        ? Promise.resolve({ data: initialItems, nextCursor: null })
        : api.listMemories({ includeAllProjects: true, limit: 100 }),
    api,
  );
  const [items, setItems] = useState<MemoryDto[]>(initialItems ?? []);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);
  const [query, setQuery] = useState("");
  const [editing, setEditing] = useState<CardDraft | null>(null);
  const [expandedProjects, setExpandedProjects] = useState<Record<string, boolean>>({});
  const [command, setCommand] = useState("");
  const [cmdPreview, setCmdPreview] = useState<MemoryCommandPreviewResponse | null>(null);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (resource.kind === "ready") {
      setItems(resource.data.data);
      setNextCursor(resource.data.nextCursor ?? null);
    }
  }, [resource]);

  const loadMoreMemories = async () => {
    if (!nextCursor || loadingMore) return;
    setLoadingMore(true);
    try {
      const page = await api.listMemories({
        includeAllProjects: true,
        limit: 100,
        cursor: nextCursor,
        ...(query.trim() ? { q: query.trim() } : {}),
      });
      setItems((cur) => {
        const seen = new Set(cur.map((m) => m.id));
        return [...cur, ...page.data.filter((m) => !seen.has(m.id))];
      });
      setNextCursor(page.nextCursor ?? null);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setLoadingMore(false);
    }
  };

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return items;
    return items.filter(
      (m) =>
        m.title.toLowerCase().includes(q) ||
        m.summary.toLowerCase().includes(q) ||
        m.content.toLowerCase().includes(q) ||
        (m.projectName ?? "").toLowerCase().includes(q),
    );
  }, [items, query]);

  const grouped = useMemo(() => groupMemories(filtered), [filtered]);

  const openEditor = (m: MemoryDto) => {
    setError(null);
    setNotice(null);
    setEditing({
      id: m.id,
      section: m.section,
      projectId: m.projectId ?? null,
      title: m.title,
      summary: m.summary,
      content: m.content,
      pinned: m.pinned,
    });
  };

  const handleDelete = async (id: string) => {
    setBusy(true);
    setError(null);
    try {
      setItems(await removeMemory(api, items, id));
      if (editing?.id === id) setEditing(null);
      setNotice("Memory deleted.");
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const handleSaveCard = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!editing || !editing.content.trim()) return;
    setBusy(true);
    setError(null);
    try {
      const cleanTitle = editing.title.trim();
      const cleanSummary = editing.summary.trim();
      if (editing.id) {
        const next = await editMemory(api, items, editing.id, {
          ...(cleanTitle ? { title: cleanTitle } : {}),
          ...(cleanSummary ? { summary: cleanSummary } : {}),
          content: editing.content.trim(),
          ...(editing.projectId ? {} : { section: editing.section }),
          pinned: editing.pinned,
        });
        setItems(next);
        setNotice(`Updated "${editing.title || "memory"}".`);
      } else {
        const next = await addMemory(api, items, {
          section: editing.section,
          ...(editing.projectId ? { projectId: editing.projectId } : {}),
          ...(cleanTitle ? { title: cleanTitle } : {}),
          ...(cleanSummary ? { summary: cleanSummary } : {}),
          content: editing.content.trim(),
          pinned: editing.pinned,
        });
        setItems(next);
        setNotice(`Saved "${editing.title || "memory"}".`);
      }
      setEditing(null);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const applyCommand = async () => {
    if (!command.trim() || busy) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const res = await sendMemoryCommand(api, command);
      if (res) {
        setCommand("");
        setCmdPreview(null);
        setNotice(res.summary);
        reload();
      }
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const handleCommand = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!command.trim() || busy) return;
    // Preview destructive commands before executing so users confirm affected cards first.
    if (!cmdPreview && /\b(forget|delete|remove|clear|erase)\b/i.test(command)) {
      setBusy(true);
      setError(null);
      try {
        const preview = await api.previewMemoryCommand({ command: command.trim() });
        setCmdPreview(preview);
        setBusy(false);
        return;
      } catch {
        setBusy(false);
      }
    }
    await applyCommand();
  };

  const toggleProject = (pid: string) =>
    setExpandedProjects((prev) => ({ ...prev, [pid]: !(prev[pid] ?? true) }));

  return (
    <div className="mem-studio">
      <div className="mem-crumb">
        <button type="button" className="mem-crumb__back" onClick={onBack}>
          <Icon name="chevron-left" size={15} />
          <span>Personalization</span>
        </button>
        <span className="mem-crumb__sep">/</span>
        <span className="mem-crumb__title">RantAI&apos;s memory</span>
        <span className="mem-crumb__spacer" />
        <input
          className="field__input mem-search"
          aria-label="Filter memories"
          placeholder="Filter memories…"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
        <Button
          size="sm"
          variant="ghost"
          icon={<Icon name="plus" size={14} />}
          disabled={!enabled || busy}
          onClick={() => setEditing({ ...EMPTY_DRAFT })}
        >
          New note
        </Button>
      </div>

      {editing ? (
        <form className="mem-editor" onSubmit={(e) => void handleSaveCard(e)}>
          <div className="mem-editor__grid">
            <label className="field">
              <span className="field__label">Title</span>
              <input
                className="field__input"
                placeholder="e.g. Tools, Preferences, Pak Budi"
                value={editing.title}
                onChange={(e) => setEditing({ ...editing, title: e.target.value })}
              />
            </label>
            {!editing.projectId ? (
              <label className="field">
                <span className="field__label">Section</span>
                <select
                  className="field__input"
                  value={editing.section}
                  onChange={(e) =>
                    setEditing({ ...editing, section: e.target.value as MemorySection })
                  }
                >
                  {MEMORY_SECTIONS.map((s) => (
                    <option key={s.key} value={s.key}>
                      {s.label}
                    </option>
                  ))}
                </select>
              </label>
            ) : null}
          </div>
          <label className="field">
            <span className="field__label">One-line summary</span>
            <input
              className="field__input"
              placeholder="Short description shown in the memory list"
              value={editing.summary}
              onChange={(e) => setEditing({ ...editing, summary: e.target.value })}
            />
          </label>
          <label className="field">
            <span className="field__label">Memory details (Markdown)</span>
            <textarea
              className="field__area mem-editor__area"
              rows={5}
              placeholder="Write factual context or preferences…"
              value={editing.content}
              onChange={(e) => setEditing({ ...editing, content: e.target.value })}
            />
          </label>
          <div className="mem-editor__foot">
            <label className="mem-pin-check">
              <input
                type="checkbox"
                checked={editing.pinned}
                onChange={(e) => setEditing({ ...editing, pinned: e.target.checked })}
              />
              <span>Pin to always include in context</span>
            </label>
            <div className="s-actions">
              <Button size="sm" variant="ghost" onClick={() => setEditing(null)}>
                Cancel
              </Button>
              <Button
                type="submit"
                size="sm"
                variant="primary"
                disabled={busy || !editing.content.trim()}
              >
                {editing.id ? "Save changes" : "Create memory"}
              </Button>
            </div>
          </div>
        </form>
      ) : null}

      <div className="mem-sections">
        {resource.kind === "loading" && items.length === 0 ? (
          <LiveNote>Loading RantAI&apos;s memory…</LiveNote>
        ) : null}
        {resource.kind === "error" ? <LiveNote>{failureCopy(resource.reason)}</LiveNote> : null}

        {MEMORY_SECTIONS.map((sec) => {
          const list = grouped.bySection[sec.key];
          if (list.length === 0 && query.trim()) return null;
          return (
            <section key={sec.key} className="mem-group">
              <h4 className="mem-group__title">{sec.label}</h4>
              {list.length === 0 ? (
                <p className="mem-group__empty">{sec.hint} — none saved yet.</p>
              ) : (
                <div className="mem-group__rows">
                  {list.map((m) => (
                    <MemoryRow
                      key={m.id}
                      item={m}
                      busy={busy}
                      onEdit={openEditor}
                      onDelete={(id) => void handleDelete(id)}
                    />
                  ))}
                </div>
              )}
            </section>
          );
        })}

        <section className="mem-group">
          <h4 className="mem-group__title">Projects</h4>
          {grouped.projects.length === 0 ? (
            <p className="mem-group__empty">Project-siloed memories appear here.</p>
          ) : (
            <div className="mem-proj-list">
              {grouped.projects.map((proj) => {
                const open = expandedProjects[proj.projectId] ?? true;
                return (
                  <div key={proj.projectId} className="mem-proj-acc">
                    <button
                      type="button"
                      className="mem-proj-acc__head"
                      aria-expanded={open}
                      onClick={() => toggleProject(proj.projectId)}
                    >
                      <Icon name={open ? "chevron-down" : "chevron-right"} size={14} />
                      <span>{proj.projectName}</span>
                    </button>
                    {open ? (
                      <div className="mem-proj-acc__body">
                        {proj.items.map((m) => (
                          <MemoryRow
                            key={m.id}
                            item={m}
                            busy={busy}
                            onEdit={openEditor}
                            onDelete={(id) => void handleDelete(id)}
                          />
                        ))}
                      </div>
                    ) : null}
                  </div>
                );
              })}
            </div>
          )}
        </section>
        {nextCursor ? (
          <div className="s-form__actions">
            <Button
              size="sm"
              variant="ghost"
              disabled={loadingMore}
              onClick={() => void loadMoreMemories()}
            >
              {loadingMore ? "Loading…" : "Load more memories"}
            </Button>
          </div>
        ) : null}
      </div>

      {cmdPreview ? (
        <section className="s-confirm" aria-label="Confirm memory command">
          <div className="s-confirm__copy">
            <b>
              Preview ({cmdPreview.action}): {cmdPreview.summary}
            </b>
            {cmdPreview.affectedCards.length > 0 ? (
              <span>Affected: {cmdPreview.affectedCards.map((c) => c.title).join(", ")}</span>
            ) : null}
          </div>
          <div className="s-confirm__acts">
            <Button size="sm" variant="ghost" onClick={() => setCmdPreview(null)}>
              Cancel
            </Button>
            <Button size="sm" variant="danger" disabled={busy} onClick={() => void applyCommand()}>
              Confirm
            </Button>
          </div>
        </section>
      ) : null}

      {notice ? <LiveNote>{notice}</LiveNote> : null}
      {error ? <LiveNote tone="danger">{error}</LiveNote> : null}

      <form
        className={cx("mem-cmdbar", !enabled && "mem-cmdbar--disabled")}
        onSubmit={(e) => void handleCommand(e)}
      >
        <input
          className="mem-cmdbar__input"
          aria-label="Tell RantAI what to change"
          placeholder={enabled ? "Tell RantAI what to change" : "Memory is turned off"}
          value={command}
          disabled={!enabled || busy}
          onChange={(e) => setCommand(e.target.value)}
        />
        <Button
          type="submit"
          size="sm"
          variant="ghost"
          iconOnly
          className="mem-cmdbar__send"
          aria-label="Apply memory change"
          disabled={!enabled || busy || command.trim().length === 0}
          icon={<Icon name="arrow-up" size={15} />}
        />
      </form>
    </div>
  );
}
