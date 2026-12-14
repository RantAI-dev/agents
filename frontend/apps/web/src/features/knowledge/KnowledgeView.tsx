import type { KbCapabilitiesDto, KbDocumentDto, KbDto } from "@rantai/api-client";
import { Button, EmptyState, Icon, Modal } from "@rantai/ui";
import { type ReactNode, useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureCopy, failureOf, useResource } from "../../lib/resource";
import "../../styles/knowledge.css";
import "../../styles/kbStatus.css";
import type { MoreMenuItem } from "../agents/MoreMenu";
import { KbLibrary } from "./KbLibrary";
import { ConfirmDelete, KbForm, KbRail } from "./KbRail";
import { KbShareModal } from "./KbShareModal";
import { type KbDraft, createKnowledgeBase, removeKnowledgeBase, replaceKb } from "./knowledge";

/** Which knowledge base and document are open. */
export interface KnowledgePlace {
  kbId: string | null;
  docId: string | null;
}

/** Where the open place lives: the address bar in the workspace, the page itself in Admin. */
export interface KnowledgeRoute {
  place: KnowledgePlace;
  go: (place: KnowledgePlace, replace?: boolean) => void;
  hrefFor: (place: KnowledgePlace) => string;
}

type Dialog = { kind: "create" } | { kind: "rename" | "delete" | "share"; kb: KbDto };

/** Settings only an admin can fix, said where uploads and searches would fail without a reason. */
export function ConfigNotice({ caps }: { caps: KbCapabilitiesDto | null }) {
  const problem = (caps as { configProblem?: string | null } | null)?.configProblem;
  if (!problem) return null;
  return (
    <div className="kb-callout" role="alert">
      <Icon name="alert" size={15} />
      <p>
        {problem === "key_rejected"
          ? "The knowledge service rejects this server's key, so uploads and search won't work."
          : "This server's knowledge key is missing a permission, so search and previews won't work."}{" "}
        An admin needs to set a new key.
      </p>
    </div>
  );
}

/** Knowledge bases: browse what is in them, open any document, add more. */
export function KnowledgeView({
  api,
  onAskKnowledge,
  chrome = "standalone",
  renderHead,
  route,
}: {
  api: RantaiApi;
  onAskKnowledge?: (kb: KbDto) => void;
  /** `embedded` drops the page title so a host page (Admin) can own the header. */
  chrome?: "standalone" | "embedded";
  /** Host header when embedded; receives the "new knowledge base" action. */
  renderHead?: (create: () => void) => ReactNode;
  route?: KnowledgeRoute;
}) {
  const [resource, reload] = useResource(() => api.listKbs(), api);
  const [capsResource] = useResource(() => api.getKbCapabilities(), api);
  const caps = capsResource.kind === "ready" ? capsResource.data : null;
  const [kbs, setKbs] = useState<KbDto[] | null>(null);
  const [cursor, setCursor] = useState<string | null>(null);
  const [localPlace, setLocalPlace] = useState<KnowledgePlace>({ kbId: null, docId: null });
  const [dialog, setDialog] = useState<Dialog | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const place = route?.place ?? localPlace;
  const go = (next: KnowledgePlace, replace?: boolean) =>
    route ? route.go(next, replace) : setLocalPlace(next);

  useEffect(() => {
    if (resource.kind !== "ready") return;
    setKbs(resource.data.data);
    setCursor(resource.data.nextCursor ?? null);
  }, [resource]);

  const list = kbs ?? [];
  // Without one in the address the first is open; an unknown one is said to be missing.
  const selected = place.kbId ? (list.find((k) => k.id === place.kbId) ?? null) : (list[0] ?? null);

  const guard = async (change: () => Promise<void>): Promise<boolean> => {
    setBusy(true);
    try {
      await change();
      setError(null);
      return true;
    } catch (err) {
      setError(failureOf(err).message);
      return false;
    } finally {
      setBusy(false);
    }
  };
  const openDialog = (next: Dialog | null) => {
    setError(null);
    setDialog(next);
  };

  const create = (draft: KbDraft) =>
    void guard(async () => {
      const out = await createKnowledgeBase(api, list, draft);
      setKbs(out.list);
      if (!out.created) return;
      openDialog(null);
      go({ kbId: out.created.id, docId: null });
    });

  const rename = (kb: KbDto, draft: KbDraft) =>
    void guard(async () => {
      const updated = await api.updateKb(kb.id, {
        name: draft.name.trim(),
        description: draft.description.trim(),
      });
      setKbs((cur) => replaceKb(cur ?? [], updated));
      openDialog(null);
    });

  const remove = (kb: KbDto) =>
    void guard(async () => {
      setKbs(await removeKnowledgeBase(api, list, kb.id));
      openDialog(null);
      go({ kbId: null, docId: null }, true);
    });

  const loadMore = () =>
    void guard(async () => {
      if (!cursor) return;
      const page = await api.listKbs(cursor);
      setKbs((cur) => {
        const base = cur ?? [];
        const seen = new Set(base.map((k) => k.id));
        return [...base, ...page.data.filter((k) => !seen.has(k.id))];
      });
      setCursor(page.nextCursor ?? null);
    });

  const actionsFor = (kb: KbDto): MoreMenuItem[] =>
    kb.canEdit === false
      ? []
      : [
          { label: "Rename", onSelect: () => openDialog({ kind: "rename", kb }) },
          { label: "Delete", danger: true, onSelect: () => openDialog({ kind: "delete", kb }) },
        ];

  const embedded = chrome === "embedded";
  const reading = place.docId !== null && selected !== null;
  const newKb = (
    <Button
      size="sm"
      variant="secondary"
      icon={<Icon name="plus" size={14} />}
      onClick={() => openDialog({ kind: "create" })}
    >
      New knowledge base
    </Button>
  );

  return (
    <div className="kb-page">
      {reading ? null : embedded ? (
        renderHead?.(() => openDialog({ kind: "create" }))
      ) : (
        <header className="kb-page__head">
          <h1 className="kb-page__title">Knowledge</h1>
          {list.length > 0 ? newKb : null}
        </header>
      )}
      <ConfigNotice caps={caps} />
      {resource.kind === "loading" ? <p className="kb-note">Loading knowledge bases…</p> : null}
      {resource.kind === "error" ? (
        <EmptyState
          icon="alert"
          title={failureCopy(resource.reason)}
          action={
            <Button size="sm" variant="secondary" onClick={reload}>
              Try again
            </Button>
          }
        />
      ) : null}
      {error && !dialog ? (
        <p className="kb-doc__error" role="alert">
          {error}
        </p>
      ) : null}
      {kbs && list.length === 0 ? (
        <EmptyState
          icon="doc"
          title="No knowledge bases yet"
          description="Add documents once, then ask about them in chat with citations."
          action={newKb}
        />
      ) : null}
      {list.length > 0 ? (
        <div className={reading ? "kb-layout kb-layout--reading" : "kb-layout"}>
          {reading ? null : (
            <KbRail
              kbs={list}
              selectedId={selected?.id ?? null}
              busy={busy}
              onSelect={(kb) => go({ kbId: kb.id, docId: null })}
              hasMore={Boolean(cursor)}
              onLoadMore={loadMore}
            />
          )}
          {selected ? (
            <KbLibrary
              key={selected.id}
              api={api}
              kb={selected}
              caps={caps}
              onKbChange={(kb) => setKbs((cur) => replaceKb(cur ?? [], kb))}
              docId={place.docId}
              onOpenDocument={(docId) => go({ kbId: selected.id, docId })}
              hrefFor={
                route
                  ? (doc: KbDocumentDto) => route.hrefFor({ kbId: selected.id, docId: doc.id })
                  : undefined
              }
              onAsk={onAskKnowledge ? () => onAskKnowledge(selected) : undefined}
              onShare={
                selected.canManageAccess !== false
                  ? () => openDialog({ kind: "share", kb: selected })
                  : undefined
              }
              actions={actionsFor(selected)}
            />
          ) : (
            <EmptyState
              icon="doc"
              title="This knowledge base isn't here"
              description="It may have been deleted, or you no longer have access."
            />
          )}
        </div>
      ) : null}
      {dialog?.kind === "create" ? (
        <Modal open title="New knowledge base" onClose={() => openDialog(null)}>
          <KbForm
            submitLabel="Create"
            busy={busy}
            error={error}
            onSubmit={create}
            onCancel={() => openDialog(null)}
          />
        </Modal>
      ) : null}
      {dialog?.kind === "rename" ? (
        <Modal open title="Rename knowledge base" onClose={() => openDialog(null)}>
          <KbForm
            initial={{ name: dialog.kb.name, description: dialog.kb.description }}
            submitLabel="Save"
            busy={busy}
            error={error}
            onSubmit={(draft) => rename(dialog.kb, draft)}
            onCancel={() => openDialog(null)}
          />
        </Modal>
      ) : null}
      {dialog?.kind === "delete" ? (
        <ConfirmDelete
          title="Delete knowledge base"
          busy={busy}
          error={error}
          onConfirm={() => remove(dialog.kb)}
          onClose={() => openDialog(null)}
        >
          “{dialog.kb.name}” and its {dialog.kb.documentCount}{" "}
          {dialog.kb.documentCount === 1 ? "document" : "documents"} will be deleted for everyone.
          This can't be undone.
        </ConfirmDelete>
      ) : null}
      {dialog?.kind === "share" ? (
        <KbShareModal
          api={api}
          kb={dialog.kb}
          onClose={() => openDialog(null)}
          onChanged={reload}
        />
      ) : null}
    </div>
  );
}
