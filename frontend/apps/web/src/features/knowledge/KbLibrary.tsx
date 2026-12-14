import type { KbCapabilitiesDto, KbDocumentDto, KbDto } from "@rantai/api-client";
import { Button, EmptyState, Icon, Modal, Segmented, SelectMenu, Tabs, cx } from "@rantai/ui";
import { type DragEvent, useEffect, useRef, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureCopy, useResource } from "../../lib/resource";
import "../../styles/kbLibrary.css";
import { MoreMenu, type MoreMenuItem } from "../agents/MoreMenu";
import { AddDocumentPanel } from "./AddDocumentPanel";
import { DocumentGrid, DocumentList } from "./DocumentCards";
import { DocumentViewer } from "./DocumentViewer";
import { KbCorpusPanel } from "./KbCorpusPanel";
import { ConfirmDelete } from "./KbRail";
import { KbSearchPanel } from "./KbSearchPanel";
import { downloadDocument } from "./downloadDocument";
import {
  type SortKey,
  type StatusFilter,
  type ViewMode,
  arrangeDocuments,
  readViewMode,
  writeViewMode,
} from "./kbFiles";
import { acceptFor } from "./kbUpload";
import { type KbDocuments, useKbDocuments } from "./useKbDocuments";

type LibraryTab = "documents" | "search" | "health";

export interface KbLibraryProps {
  api: RantaiApi;
  kb: KbDto;
  caps: KbCapabilitiesDto | null;
  onKbChange: (kb: KbDto) => void;
  /** The document that is open, or null for the library itself. */
  docId: string | null;
  onOpenDocument: (docId: string | null) => void;
  hrefFor?: ((doc: KbDocumentDto) => string) | undefined;
  onAsk?: (() => void) | undefined;
  /** Share, rename and delete for this knowledge base. */
  actions: readonly MoreMenuItem[];
  onShare?: (() => void) | undefined;
}

export interface LibraryControls {
  query: string;
  status: StatusFilter;
  sort: SortKey;
  view: ViewMode;
}

export function LibraryToolbar({
  value,
  onChange,
}: {
  value: LibraryControls;
  onChange: (patch: Partial<LibraryControls>) => void;
}) {
  return (
    <div className="kb-tools">
      <label className="kb-filter">
        <Icon name="search" size={14} />
        <input
          type="search"
          aria-label="Filter documents"
          placeholder="Filter documents"
          value={value.query}
          onChange={(e) => onChange({ query: e.target.value })}
        />
      </label>
      <SelectMenu
        variant="inline"
        ariaLabel="Status"
        value={value.status}
        options={[
          { value: "all", label: "Any status" },
          { value: "ready", label: "Ready" },
          { value: "indexing", label: "Indexing" },
          { value: "failed", label: "Failed" },
        ]}
        onChange={(status) => onChange({ status })}
      />
      <SelectMenu
        variant="inline"
        ariaLabel="Sort by"
        value={value.sort}
        options={[
          { value: "newest", label: "Newest" },
          { value: "name", label: "Name" },
          { value: "type", label: "Type" },
        ]}
        onChange={(sort) => onChange({ sort })}
      />
      <Segmented
        label="Layout"
        value={value.view}
        onChange={(view) => onChange({ view })}
        options={[
          { value: "grid", label: "Grid", icon: "grid" },
          { value: "list", label: "List", icon: "list" },
        ]}
      />
    </div>
  );
}

function DocumentsTab({
  api,
  kb,
  library,
  hrefFor,
  onOpen,
  onAdd,
  onDownload,
  onDelete,
}: {
  api: RantaiApi;
  kb: KbDto;
  library: KbDocuments;
  hrefFor?: ((doc: KbDocumentDto) => string) | undefined;
  onOpen: (doc: KbDocumentDto) => void;
  onAdd: () => void;
  onDownload: (doc: KbDocumentDto) => void;
  onDelete: (doc: KbDocumentDto) => void;
}) {
  const [controls, setControls] = useState<LibraryControls>(() => ({
    query: "",
    status: "all",
    sort: "newest",
    view: readViewMode(),
  }));
  const { resource, docs } = library;
  const canEdit = kb.canEdit !== false;

  if (resource.kind === "loading") {
    return (
      <output className="kb-grid" aria-label="Loading documents">
        {[0, 1, 2].map((n) => (
          <span key={n} className="kb-card kb-card--ghost" />
        ))}
      </output>
    );
  }
  if (resource.kind === "error") {
    return (
      <EmptyState
        icon="alert"
        title={failureCopy(resource.reason)}
        action={
          <Button size="sm" variant="secondary" onClick={library.reload}>
            Try again
          </Button>
        }
      />
    );
  }
  if (docs.length === 0) {
    return (
      <EmptyState
        icon="doc"
        title="No documents yet"
        description={
          canEdit
            ? "Drop files anywhere on this page, or paste text."
            : "You have view-only access."
        }
        action={
          canEdit ? (
            <Button variant="primary" icon={<Icon name="plus" size={15} />} onClick={onAdd}>
              Add documents
            </Button>
          ) : undefined
        }
      />
    );
  }

  const shown = arrangeDocuments(docs, controls);
  const collection = {
    docs: shown,
    jobs: library.jobs,
    busy: library.busy,
    canEdit,
    hrefFor,
    onOpen,
    onRetry: (doc: KbDocumentDto) => void library.retry(doc),
    onDownload,
    onDelete,
  };
  return (
    <>
      <LibraryToolbar
        value={controls}
        onChange={(patch) => {
          if (patch.view) writeViewMode(patch.view);
          setControls((c) => ({ ...c, ...patch }));
        }}
      />
      {shown.length === 0 ? (
        <p className="kb-note">
          No documents match.{" "}
          <button
            type="button"
            className="kb-link"
            onClick={() => setControls((c) => ({ ...c, query: "", status: "all" }))}
          >
            Clear filters
          </button>
        </p>
      ) : controls.view === "grid" ? (
        <DocumentGrid api={api} {...collection} />
      ) : (
        <DocumentList {...collection} />
      )}
      {library.hasMore ? (
        <Button
          size="sm"
          variant="secondary"
          className="kb-more"
          disabled={library.busy}
          onClick={() => void library.loadMore()}
        >
          Load more documents
        </Button>
      ) : null}
    </>
  );
}

/** Opens `docId` even when the list has not reached it, as with a shared address. */
function useOpenDocument(api: RantaiApi, kb: KbDto, docId: string | null, library: KbDocuments) {
  const listed = library.docs.find((d) => d.id === docId) ?? null;
  const settled = library.resource.kind !== "loading";
  const missing = docId !== null && listed === null && settled;
  const [fetched] = useResource(
    async (key: string | null) => (key ? await api.getKbDocument(kb.id, key) : null),
    missing ? docId : null,
  );
  if (docId === null) return { doc: null, failed: false };
  if (listed) return { doc: listed, failed: false };
  const doc = fetched.kind === "ready" && fetched.data?.id === docId ? fetched.data : null;
  return { doc, failed: missing && fetched.kind === "error" };
}

/** One knowledge base: its documents to browse and open, a search test, and its feeds. */
export function KbLibrary({
  api,
  kb,
  caps,
  onKbChange,
  docId,
  onOpenDocument,
  hrefFor,
  onAsk,
  actions,
  onShare,
}: KbLibraryProps) {
  const library = useKbDocuments(api, kb, caps, onKbChange);
  const [tab, setTab] = useState<LibraryTab>("documents");
  const [adding, setAdding] = useState<File[] | null>(null);
  const [deleting, setDeleting] = useState<KbDocumentDto | null>(null);
  const [downloadError, setDownloadError] = useState<string | null>(null);
  const [dragging, setDragging] = useState(false);
  const depth = useRef(0);
  const open = useOpenDocument(api, kb, docId, library);
  const canEdit = kb.canEdit !== false;

  // biome-ignore lint/correctness/useExhaustiveDependencies: an old error does not follow to the next document.
  useEffect(() => {
    setDownloadError(null);
    library.clearError();
  }, [docId]);

  const download = (doc: KbDocumentDto) => {
    setDownloadError(null);
    void downloadDocument(api, doc).then(setDownloadError);
  };
  const error = downloadError ?? (adding || deleting ? null : library.error);

  const drop = canEdit && docId === null && !adding;
  const carriesFiles = (e: DragEvent) => drop && e.dataTransfer.types.includes("Files");
  const dropHandlers = {
    onDragEnter: (e: DragEvent) => {
      if (!carriesFiles(e)) return;
      depth.current += 1;
      setDragging(true);
    },
    onDragOver: (e: DragEvent) => {
      if (carriesFiles(e)) e.preventDefault();
    },
    // Enter and leave also fire for every child; only the last leave is a real one.
    onDragLeave: () => {
      depth.current = Math.max(0, depth.current - 1);
      if (depth.current === 0) setDragging(false);
    },
    onDrop: (e: DragEvent) => {
      depth.current = 0;
      setDragging(false);
      if (!carriesFiles(e)) return;
      e.preventDefault();
      const files = Array.from(e.dataTransfer.files);
      if (files.length > 0) setAdding(files);
    },
  };

  return (
    <div className={cx("kb-panel", dragging && "is-dragging")} {...dropHandlers}>
      {docId !== null ? (
        open.doc ? (
          <DocumentViewer
            key={open.doc.id}
            api={api}
            kb={kb}
            doc={open.doc}
            caps={caps}
            job={library.jobs[open.doc.id]}
            busy={library.busy}
            error={error}
            onBack={() => onOpenDocument(null)}
            onDownload={() => open.doc && download(open.doc)}
            onDelete={() => setDeleting(open.doc)}
            onRetry={() => open.doc && void library.retry(open.doc)}
            onChanged={(doc) => library.patch(doc.id, doc)}
          />
        ) : open.failed ? (
          <EmptyState
            icon="doc"
            title="This document isn't here"
            description="It may have been deleted, or you no longer have access."
            action={
              <Button size="sm" variant="secondary" onClick={() => onOpenDocument(null)}>
                Back to {kb.name}
              </Button>
            }
          />
        ) : (
          <p className="kb-note">Loading document…</p>
        )
      ) : null}
      {/* Hidden, not gone: going back keeps the filter, the layout and the scroll position. */}
      <div className="kb-library" hidden={docId !== null}>
        <header className="kb-panel__head">
          <div className="kb-panel__name">
            <h2 className="kb-panel__title">{kb.name}</h2>
            {kb.description ? <p className="kb-panel__desc">{kb.description}</p> : null}
          </div>
          <div className="kb-panel__acts">
            {onAsk ? (
              <Button
                size="sm"
                variant="ghost"
                icon={<Icon name="sparkle" size={14} />}
                onClick={onAsk}
              >
                Ask in chat
              </Button>
            ) : null}
            {onShare ? (
              <Button size="sm" variant="ghost" onClick={onShare}>
                Share
              </Button>
            ) : null}
            {actions.length > 0 ? (
              <MoreMenu label={`Actions for ${kb.name}`} items={actions} />
            ) : null}
            {canEdit ? (
              <Button
                size="sm"
                variant="primary"
                icon={<Icon name="plus" size={14} />}
                onClick={() => setAdding([])}
              >
                Add documents
              </Button>
            ) : null}
          </div>
        </header>
        {error ? (
          <p className="kb-doc__error" role="alert">
            {error}
          </p>
        ) : null}
        <Tabs
          label="Knowledge base"
          value={tab}
          onChange={setTab}
          items={[
            { id: "documents", label: "Documents", count: kb.documentCount },
            { id: "search", label: "Test search" },
            { id: "health", label: "Feeds & health" },
          ]}
        >
          {tab === "documents" ? (
            <DocumentsTab
              api={api}
              kb={kb}
              library={library}
              hrefFor={hrefFor}
              onOpen={(doc) => onOpenDocument(doc.id)}
              onAdd={() => setAdding([])}
              onDownload={download}
              onDelete={setDeleting}
            />
          ) : tab === "search" ? (
            <KbSearchPanel api={api} kb={kb} caps={caps} />
          ) : (
            <KbCorpusPanel api={api} kb={kb} />
          )}
        </Tabs>
      </div>
      {dragging ? (
        <div className="kb-dropveil" aria-hidden="true">
          <Icon name="upload" size={26} />
          Drop to add to {kb.name}
        </div>
      ) : null}
      {adding ? (
        <Modal open title={`Add to ${kb.name}`} onClose={() => setAdding(null)}>
          <AddDocumentPanel
            busy={library.busy}
            accept={acceptFor(caps)}
            initialFiles={adding}
            progress={library.progress}
            error={library.error}
            {...(caps ? { formatCount: caps.extensions.length } : {})}
            {...(caps?.maxFileBytes ? { maxFileBytes: caps.maxFileBytes } : {})}
            onAdd={async (submission) => {
              const out = await library.add(submission);
              if (out === true) setAdding(null);
              return out;
            }}
          />
        </Modal>
      ) : null}
      {deleting ? (
        <ConfirmDelete
          title="Delete document"
          busy={library.busy}
          error={library.error}
          onClose={() => setDeleting(null)}
          onConfirm={() =>
            void library.remove(deleting).then((ok) => {
              if (!ok) return;
              setDeleting(null);
              if (docId === deleting.id) onOpenDocument(null);
            })
          }
        >
          “{deleting.title}” will no longer be found or cited in chat. This can't be undone.
        </ConfirmDelete>
      ) : null}
    </div>
  );
}
