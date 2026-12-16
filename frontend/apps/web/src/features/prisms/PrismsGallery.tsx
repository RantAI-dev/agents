import type { DesignSystemDto, PrismDto, PrismKind, RantaiApi } from "@rantai/api-client";
import { Button, EmptyState, Icon, Modal, SelectMenu } from "@rantai/ui";
import { type FormEvent, type ReactNode, useEffect, useRef, useState } from "react";
import {
  type OwnershipScope,
  OwnershipTabs,
  filterByOwnership,
} from "../../components/OwnershipTabs";
import { type Resource, failureCopy } from "../../lib/resource";
import "./prismGallery.css";
import { PrismThumb } from "./PrismThumb";
import { SharePopover } from "./SharePopover";
import { MotionBriefFields } from "./motion/MotionBriefFields";
import { MOTION_DEFAULTS, motionBrief } from "./motion/starter";
import { PRISM_KINDS, asPrismKind, shownVersion } from "./prismModel";
import {
  BLANK_FORMATS,
  HUMAN_KIND_LABELS,
  PRISM_TEMPLATES,
  PrismCardCover,
  type PrismTemplate,
  QUICK_INTENTS,
} from "./prismTemplates";

export interface PromptBriefInput {
  prompt: string;
  designSystemId: string | null;
  /** The template's kind, as a suggestion; a format the brief names wins on the server. */
  kind?: PrismKind | undefined;
}

export interface PrismsGalleryProps {
  prisms: Resource<PrismDto[]>;
  onRetry: () => void;
  onOpen: (prism: PrismDto) => void;
  onCreate: (input: {
    title: string;
    kind: PrismKind;
    designSystemId?: string | null;
  }) => Promise<void>;
  /** Prompt-first creation routed into Chat -> split Prism Canvas. */
  onCreateWithPrompt?: ((input: PromptBriefInput) => void) | undefined;
  onDuplicate?: ((prism: PrismDto) => Promise<void>) | undefined;
  onDelete?: ((prism: PrismDto) => Promise<void>) | undefined;
  onSearchChange?: ((query: string) => void) | undefined;
  api?: RantaiApi | undefined;
  designSystemChoices?: readonly DesignSystemDto[] | undefined;
  initialScope?: OwnershipScope;
  initialCreateOpen?: boolean;
  /** The Design systems tab's content; owned by the caller because it loads its own data. */
  designSystems?: ReactNode;
  initialSection?: GallerySection;
}

export type GallerySection = "prisms" | "templates" | "design-systems";

function formatShortDate(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  return d.toLocaleDateString("en-US", { month: "short", day: "numeric" });
}

export function PrismsGallery({
  prisms,
  onRetry,
  onOpen,
  onCreate,
  onCreateWithPrompt,
  onDuplicate,
  onDelete,
  onSearchChange,
  api,
  designSystemChoices = [],
  initialScope = "all",
  initialCreateOpen = false,
  designSystems,
  initialSection = "prisms",
}: PrismsGalleryProps) {
  const [section, setSection] = useState<GallerySection>(initialSection);
  const [scope, setScope] = useState<OwnershipScope>(initialScope);
  const [query, setQuery] = useState("");
  const [creating, setCreating] = useState(initialCreateOpen);
  const [prefillBrief, setPrefillBrief] = useState("");
  const [prefillTitle, setPrefillTitle] = useState("");
  const [prefillKind, setPrefillKind] = useState<PrismKind | undefined>(undefined);
  const [openMenuId, setOpenMenuId] = useState<string | null>(null);
  const [sharingPrism, setSharingPrism] = useState<PrismDto | null>(null);
  const [deletingPrism, setDeletingPrism] = useState<PrismDto | null>(null);
  const [actionBusy, setActionBusy] = useState(false);

  const all = prisms.kind === "ready" ? prisms.data : [];
  const scoped = filterByOwnership(all, scope);
  const q = query.trim().toLowerCase();
  const shown = q ? scoped.filter((p) => p.title.toLowerCase().includes(q)) : scoped;

  const updateQuery = (next: string) => {
    setQuery(next);
    onSearchChange?.(next);
  };

  const openComposer = (template?: PrismTemplate) => {
    setPrefillBrief(template?.brief ?? "");
    setPrefillTitle(template?.title ?? "");
    setPrefillKind(template?.coverKind);
    setCreating(true);
  };

  useEffect(() => {
    if (!openMenuId) return;
    const onDocClick = () => setOpenMenuId(null);
    window.addEventListener("click", onDocClick);
    return () => window.removeEventListener("click", onDocClick);
  }, [openMenuId]);

  return (
    <section className="pz-page" aria-label="Prisms">
      <header className="pz-head">
        <div>
          <h1 className="pz-title">Prisms</h1>
          <p className="pz-subtitle">
            Interactive apps, decks, diagrams, and documents built with RantAI.
          </p>
        </div>
        {section !== "design-systems" ? (
          <Button
            variant="primary"
            icon={<Icon name="plus" size={15} />}
            onClick={() => openComposer()}
          >
            New Prism
          </Button>
        ) : null}
      </header>

      <div className="pz-sections" role="tablist" aria-label="Prisms sections">
        {(
          [
            ["prisms", "Your Prisms"],
            ["templates", "Templates"],
            ["design-systems", "Design systems"],
          ] as const
        ).map(([id, label]) => (
          <button
            key={id}
            type="button"
            role="tab"
            id={`pz-section-${id}`}
            aria-selected={section === id}
            className="pz-section"
            onClick={() => setSection(id)}
          >
            {label}
          </button>
        ))}
      </div>

      {section === "design-systems" ? (
        designSystems
      ) : section === "templates" ? (
        <TemplateGrid onRemix={openComposer} />
      ) : (
        <>
          <div className="own-bar">
            <OwnershipTabs
              value={scope}
              onChange={setScope}
              ariaLabel="Filter Prisms by ownership"
            />
            <div className="own-bar__right">
              <label className="own-search">
                <Icon name="search" size={14} />
                <input
                  type="search"
                  placeholder="Search Prisms"
                  aria-label="Search Prisms"
                  value={query}
                  onChange={(e) => updateQuery(e.target.value)}
                />
              </label>
            </div>
          </div>

          {prisms.kind === "loading" ? (
            <ul className="pz-grid" aria-busy="true" aria-label="Loading Prisms">
              {[0, 1, 2, 3].map((i) => (
                <li key={i} className="pz-card pz-card--skeleton" aria-hidden="true" />
              ))}
            </ul>
          ) : prisms.kind === "error" ? (
            <div className="pz-state">
              <EmptyState
                icon="alert"
                title="Prisms didn't load"
                description={failureCopy(prisms.reason)}
                action={<Button onClick={onRetry}>Try again</Button>}
              />
            </div>
          ) : shown.length === 0 ? (
            <div className="pz-empty-showcase">
              {all.length === 0 && !q ? (
                <>
                  <div className="pz-empty-hero">
                    <h2>Start from a template or describe what you need</h2>
                    <p>
                      Pick a curated specimen below to remix, or create something from scratch with
                      AI.
                    </p>
                  </div>
                  <TemplateGrid onRemix={openComposer} />
                </>
              ) : (
                <div className="pz-state">
                  <EmptyState
                    icon="prism"
                    title="No matching Prisms"
                    description="Try a different search term or ownership filter."
                  />
                </div>
              )}
            </div>
          ) : (
            <ul className="pz-grid">
              {shown.map((p) => {
                const kind = asPrismKind(p.kind);
                const dateLabel = formatShortDate(p.updatedAt ?? p.createdAt);
                const menuOpen = openMenuId === p.id;
                const hasMenu = Boolean(onDuplicate || onDelete || api);
                return (
                  <li key={p.id} className="pz-card-wrap">
                    <div className="pz-card">
                      <PrismThumb api={api} prism={p} />
                      <div className="pz-card__body">
                        <button
                          type="button"
                          className="pz-card__title pz-card__open"
                          title={p.title}
                          onClick={() => onOpen(p)}
                        >
                          {p.title}
                        </button>
                        <span className="pz-card__meta">
                          <span>{HUMAN_KIND_LABELS[kind]}</span>
                          <span aria-hidden="true">·</span>
                          <span>
                            {shownVersion(p) === null ? "Not ready" : `v${shownVersion(p)}`}
                          </span>
                          {dateLabel ? (
                            <>
                              <span aria-hidden="true">·</span>
                              <span>{dateLabel}</span>
                            </>
                          ) : null}
                        </span>
                      </div>
                    </div>
                    {hasMenu ? (
                      <div className="pz-card-menu">
                        <button
                          type="button"
                          className="pz-card-menu__btn"
                          aria-label={`Actions for ${p.title}`}
                          aria-expanded={menuOpen}
                          aria-haspopup="menu"
                          onClick={(e) => {
                            e.stopPropagation();
                            setOpenMenuId(menuOpen ? null : p.id);
                          }}
                        >
                          <Icon name="more" size={14} />
                        </button>
                        {menuOpen ? (
                          <div className="pz-card-menu__pop" role="menu">
                            {onDuplicate ? (
                              <button
                                type="button"
                                role="menuitem"
                                onClick={() => {
                                  setOpenMenuId(null);
                                  void onDuplicate(p);
                                }}
                              >
                                Duplicate
                              </button>
                            ) : null}
                            {api && shownVersion(p) !== null ? (
                              <button
                                type="button"
                                role="menuitem"
                                onClick={() => {
                                  setOpenMenuId(null);
                                  setSharingPrism(p);
                                }}
                              >
                                Share link
                              </button>
                            ) : null}
                            {onDelete && p.ownedByMe ? (
                              <button
                                type="button"
                                role="menuitem"
                                className="is-danger"
                                onClick={() => {
                                  setOpenMenuId(null);
                                  setDeletingPrism(p);
                                }}
                              >
                                Delete
                              </button>
                            ) : null}
                          </div>
                        ) : null}
                      </div>
                    ) : null}
                  </li>
                );
              })}
            </ul>
          )}
        </>
      )}

      <NewPrismModal
        open={creating}
        initialBrief={prefillBrief}
        initialTitle={prefillTitle}
        initialKind={prefillKind}
        designSystemChoices={designSystemChoices}
        onClose={() => setCreating(false)}
        onCreate={onCreate}
        onCreateWithPrompt={onCreateWithPrompt}
      />

      {api && sharingPrism ? (
        <Modal open onClose={() => setSharingPrism(null)} title={`Share "${sharingPrism.title}"`}>
          <SharePopover
            api={api}
            prismId={sharingPrism.id}
            version={shownVersion(sharingPrism) ?? sharingPrism.latestVersion}
            title={sharingPrism.title}
            kind={asPrismKind(sharingPrism.kind)}
            onClose={() => setSharingPrism(null)}
          />
        </Modal>
      ) : null}

      {deletingPrism && onDelete ? (
        <Modal open onClose={() => setDeletingPrism(null)} title="Delete Prism?">
          <p className="pz-note">
            <b>{deletingPrism.title}</b> and all its versions and public links will be removed.
          </p>
          <div className="pz-form__actions">
            <Button onClick={() => setDeletingPrism(null)}>Cancel</Button>
            <Button
              variant="danger"
              disabled={actionBusy}
              onClick={() => {
                setActionBusy(true);
                void onDelete(deletingPrism).finally(() => {
                  setActionBusy(false);
                  setDeletingPrism(null);
                });
              }}
            >
              {actionBusy ? "Deleting…" : "Delete"}
            </Button>
          </div>
        </Modal>
      ) : null}
    </section>
  );
}

function TemplateGrid({ onRemix }: { onRemix: (template: PrismTemplate) => void }) {
  return (
    <ul className="pz-grid pz-grid--templates" aria-label="Prism templates">
      {PRISM_TEMPLATES.map((t) => (
        <li key={t.id} className="pz-template-card">
          <PrismCardCover kind={t.coverKind} variant="template" />
          <div className="pz-template-card__body">
            <span className="pz-template-card__cat">{t.category}</span>
            <b className="pz-card__title">{t.title}</b>
            <p className="pz-template-card__desc">{t.summary}</p>
            <div className="pz-template-card__foot">
              <Button size="sm" variant="secondary" onClick={() => onRemix(t)}>
                Remix
              </Button>
            </div>
          </div>
        </li>
      ))}
    </ul>
  );
}

/** What a brief from the composer asks the chat for; a template keeps its kind as a hint. */
export function promptBrief(
  prompt: string,
  designSystemId: string,
  kind: PrismKind | undefined,
): PromptBriefInput {
  return { prompt, designSystemId: designSystemId || null, ...(kind ? { kind } : {}) };
}

function NewPrismModal({
  open,
  initialBrief,
  initialTitle,
  initialKind,
  designSystemChoices,
  onClose,
  onCreate,
  onCreateWithPrompt,
}: {
  open: boolean;
  initialBrief: string;
  /** The kind of the template the brief came from, if any. */
  initialKind?: PrismKind | undefined;
  initialTitle: string;
  designSystemChoices: readonly DesignSystemDto[];
  onClose: () => void;
  onCreate: (input: {
    title: string;
    kind: PrismKind;
    designSystemId?: string | null;
  }) => Promise<void>;
  onCreateWithPrompt?: ((input: PromptBriefInput) => void) | undefined;
}) {
  const [mode, setMode] = useState<"prompt" | "blank">(onCreateWithPrompt ? "prompt" : "blank");
  const [brief, setBrief] = useState(initialBrief);
  const [title, setTitle] = useState(initialTitle);
  const [kind, setKind] = useState<PrismKind>("react");
  const [designSystemId, setDesignSystemId] = useState<string>("");
  const [motion, setMotion] = useState(MOTION_DEFAULTS);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    if (!open) return;
    setBrief(initialBrief);
    setTitle(initialTitle);
    setMode(onCreateWithPrompt ? "prompt" : "blank");
    setMotion(MOTION_DEFAULTS);
    setError(null);
  }, [open, initialBrief, initialTitle, onCreateWithPrompt]);

  const submitPrompt = (e: FormEvent) => {
    e.preventDefault();
    const cleaned = brief.trim();
    if (!cleaned || !onCreateWithPrompt) return;
    onClose();
    const prompt = initialKind === "motion" ? motionBrief(cleaned, motion) : cleaned;
    onCreateWithPrompt(promptBrief(prompt, designSystemId, initialKind));
  };

  const submitBlank = (e: FormEvent) => {
    e.preventDefault();
    if (!title.trim()) return;
    setBusy(true);
    setError(null);
    onCreate({
      title,
      kind,
      designSystemId: designSystemId || null,
    })
      .then(() => {
        setTitle("");
        onClose();
      })
      .catch(() => setError("Couldn't create the Prism. Try again."))
      .finally(() => setBusy(false));
  };

  return (
    <Modal
      open={open}
      onClose={onClose}
      title={mode === "prompt" ? "What would you like to make?" : "New blank Prism"}
    >
      {mode === "prompt" && onCreateWithPrompt ? (
        <form className="cmodal pz-prompt-modal" onSubmit={submitPrompt}>
          <textarea
            ref={textareaRef}
            className="pz-prompt-modal__input"
            rows={4}
            value={brief}
            onChange={(e) => setBrief(e.target.value)}
            placeholder="Describe a dashboard, slide deck, architecture diagram, calculator, or launch brief…"
          />
          {initialKind === "motion" ? (
            <MotionBriefFields value={motion} onChange={setMotion} />
          ) : null}
          <div className="pz-intent-chips" aria-label="Quick ideas">
            {QUICK_INTENTS.map((q) => (
              <button
                key={q.label}
                type="button"
                className="pz-intent-chip"
                onClick={() => {
                  setBrief(q.prompt);
                  textareaRef.current?.focus();
                }}
              >
                {q.label}
              </button>
            ))}
          </div>
          {designSystemChoices.length > 0 ? (
            <div className="cmodal__field">
              <span>Design system (optional)</span>
              <SelectMenu
                ariaLabel="Design system (optional)"
                value={designSystemId}
                options={[
                  { value: "", label: "Default editorial theme" },
                  ...designSystemChoices.map((ds) => ({ value: ds.id, label: ds.name })),
                ]}
                onChange={setDesignSystemId}
              />
            </div>
          ) : null}
          <div className="pz-prompt-modal__foot">
            <button type="button" className="pz-link-btn" onClick={() => setMode("blank")}>
              Start from a blank canvas
            </button>
            <div className="cmodal__actions">
              <Button variant="ghost" size="sm" onClick={onClose}>
                Cancel
              </Button>
              <Button type="submit" variant="primary" size="sm" disabled={!brief.trim()}>
                Create with AI
              </Button>
            </div>
          </div>
        </form>
      ) : (
        <form className="cmodal" onSubmit={submitBlank}>
          <label className="cmodal__field">
            <span>Title</span>
            <input
              className="cmodal__input"
              value={title}
              onChange={(e) => setTitle(e.target.value)}
              placeholder="Q3 pricing overview"
            />
          </label>
          <div className="cmodal__field">
            <span>Deliverable type</span>
            <SelectMenu
              ariaLabel="Deliverable type"
              value={kind}
              options={BLANK_FORMATS.map((f) => ({ value: f.kind, label: f.label }))}
              onChange={(v) => {
                if ((PRISM_KINDS as readonly string[]).includes(v)) setKind(v as PrismKind);
              }}
            />
          </div>
          {designSystemChoices.length > 0 ? (
            <div className="cmodal__field">
              <span>Design system (optional)</span>
              <SelectMenu
                ariaLabel="Design system (optional)"
                value={designSystemId}
                options={[
                  { value: "", label: "Default editorial theme" },
                  ...designSystemChoices.map((ds) => ({ value: ds.id, label: ds.name })),
                ]}
                onChange={setDesignSystemId}
              />
            </div>
          ) : null}
          {error ? (
            <p className="cmodal__error" role="alert">
              {error}
            </p>
          ) : null}
          <div className="pz-prompt-modal__foot">
            {onCreateWithPrompt ? (
              <button type="button" className="pz-link-btn" onClick={() => setMode("prompt")}>
                Describe with AI instead
              </button>
            ) : (
              <span />
            )}
            <div className="cmodal__actions">
              <Button variant="ghost" size="sm" onClick={onClose}>
                Cancel
              </Button>
              <Button type="submit" variant="primary" size="sm" disabled={busy || !title.trim()}>
                {busy ? "Creating…" : "Create"}
              </Button>
            </div>
          </div>
        </form>
      )}
    </Modal>
  );
}
