import type { PrismDto, PrismKind } from "@rantai/api-client";
import { Button, EmptyState, Icon, Modal } from "@rantai/ui";
import { type FormEvent, type ReactNode, useState } from "react";
import {
  type OwnershipScope,
  OwnershipTabs,
  filterByOwnership,
} from "../../components/OwnershipTabs";
import { type Resource, failureCopy } from "../../lib/resource";
import {
  KIND_FILTERS,
  KIND_LABELS,
  type KindFilter,
  PRISM_KINDS,
  asPrismKind,
  filterPrisms,
} from "./prismModel";

export interface PrismsGalleryProps {
  prisms: Resource<PrismDto[]>;
  onRetry: () => void;
  onOpen: (prism: PrismDto) => void;
  onCreate: (input: { title: string; kind: PrismKind }) => Promise<void>;
  initialKind?: KindFilter;
  initialScope?: OwnershipScope;
  initialCreateOpen?: boolean;
  /** The Design systems tab's content; owned by the caller because it loads its own data. */
  designSystems?: ReactNode;
  initialSection?: GallerySection;
}

export type GallerySection = "prisms" | "design-systems";

export function PrismsGallery({
  prisms,
  onRetry,
  onOpen,
  onCreate,
  initialKind = "all",
  initialScope = "all",
  initialCreateOpen = false,
  designSystems,
  initialSection = "prisms",
}: PrismsGalleryProps) {
  const [section, setSection] = useState<GallerySection>(initialSection);
  const [scope, setScope] = useState<OwnershipScope>(initialScope);
  const [kind, setKind] = useState<KindFilter>(initialKind);
  const [query, setQuery] = useState("");
  const [creating, setCreating] = useState(initialCreateOpen);
  const all = prisms.kind === "ready" ? prisms.data : [];
  const scoped = filterByOwnership(all, scope);
  const shown = filterPrisms(scoped, kind, query);

  return (
    <section className="pz-page" aria-label="Prisms">
      <header className="pz-head">
        <h1 className="pz-title">Prisms</h1>
        {section === "prisms" ? (
          <Button
            variant="primary"
            icon={<Icon name="plus" size={15} />}
            onClick={() => setCreating(true)}
          >
            New Prism
          </Button>
        ) : null}
      </header>

      <div className="pz-sections" role="tablist" aria-label="Prisms sections">
        {(
          [
            ["prisms", "Prisms"],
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
      ) : (
        <>
          <div className="own-bar">
            <OwnershipTabs
              value={scope}
              onChange={setScope}
              ariaLabel="Filter Prisms by ownership"
            />
            <div className="own-bar__right">
              <div className="pz-pills" role="tablist" aria-label="Filter by kind">
                {KIND_FILTERS.map((k) => (
                  <button
                    key={k}
                    type="button"
                    role="tab"
                    aria-selected={kind === k}
                    className="pz-pill"
                    onClick={() => setKind(k)}
                  >
                    {k === "all" ? "All" : KIND_LABELS[k]}
                  </button>
                ))}
              </div>
              <label className="own-search">
                <Icon name="search" size={14} />
                <input
                  type="search"
                  placeholder="Search Prisms"
                  aria-label="Search Prisms"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                />
              </label>
            </div>
          </div>

          {prisms.kind === "loading" ? (
            <ul className="pz-grid" aria-busy="true" aria-label="Loading Prisms">
              {[0, 1, 2].map((i) => (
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
            <div className="pz-state">
              <EmptyState
                icon="prism"
                title={all.length === 0 ? "No Prisms yet" : "No matching Prisms"}
                description={
                  all.length === 0 ? "Pages, decks and diagrams you make live here." : undefined
                }
              />
            </div>
          ) : (
            <ul className="pz-grid">
              {shown.map((p) => (
                <li key={p.id}>
                  <button type="button" className="pz-card" onClick={() => onOpen(p)}>
                    <span className="pz-thumb" aria-hidden="true">
                      <Icon name="prism" size={22} />
                    </span>
                    <span className="pz-card__body">
                      <b className="pz-card__title">{p.title}</b>
                      <span className="pz-card__meta">
                        <span className="pz-kind">{KIND_LABELS[asPrismKind(p.kind)]}</span>
                        <span>v{p.latestVersion}</span>
                        <span>{new Date(p.createdAt).toLocaleDateString()}</span>
                      </span>
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          )}
        </>
      )}

      <NewPrismModal open={creating} onClose={() => setCreating(false)} onCreate={onCreate} />
    </section>
  );
}

function NewPrismModal({
  open,
  onClose,
  onCreate,
}: {
  open: boolean;
  onClose: () => void;
  onCreate: (input: { title: string; kind: PrismKind }) => Promise<void>;
}) {
  const [title, setTitle] = useState("");
  const [kind, setKind] = useState<PrismKind>("html");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!title.trim()) return;
    setBusy(true);
    setError(null);
    onCreate({ title, kind })
      .then(() => {
        setTitle("");
        onClose();
      })
      .catch(() => setError("Couldn't create the Prism. Try again."))
      .finally(() => setBusy(false));
  };

  return (
    <Modal open={open} onClose={onClose} title="New Prism">
      <form className="cmodal" onSubmit={submit}>
        <label className="cmodal__field">
          <span>Title</span>
          <input
            className="cmodal__input"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            placeholder="Q3 pricing page"
          />
        </label>
        <fieldset className="pz-field pz-kinds">
          <legend>Kind</legend>
          {PRISM_KINDS.map((k) => (
            <label key={k} className="pz-kind-opt">
              <input
                type="radio"
                name="prism-kind"
                value={k}
                checked={kind === k}
                onChange={() => setKind(k)}
              />
              {KIND_LABELS[k]}
            </label>
          ))}
        </fieldset>
        {error ? (
          <p className="cmodal__error" role="alert">
            {error}
          </p>
        ) : null}
        <div className="cmodal__actions">
          <Button variant="ghost" size="sm" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" variant="primary" size="sm" disabled={busy || !title.trim()}>
            {busy ? "Creating…" : "Create"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}
