import type { KbDto } from "@rantai/api-client";
import { Button, Icon, Modal, PixelIcon, cx } from "@rantai/ui";
import { type DragEvent, type ReactNode, useRef, useState } from "react";
import {
  ATTACH_ACCEPT,
  ATTACH_EXTENSIONS,
  type Attachment,
  MAX_ATTACH_BYTES,
  MAX_ATTACH_FILES,
  addAttachments,
  formatBytes,
} from "./attachments";
import {
  type ContextCatalog,
  type PrismPick,
  prismKindLabel,
  shortStamp,
  toggleId,
} from "./chatContext";
import { Glyph } from "./glyphs";
import "./attachModal.css";

export type AttachTab = "all" | "prisms" | "knowledge" | "upload";

export const ATTACH_TABS: readonly { id: AttachTab; label: string }[] = [
  { id: "all", label: "All" },
  { id: "prisms", label: "Prisms" },
  { id: "knowledge", label: "Knowledge" },
  { id: "upload", label: "Upload" },
];

export interface AttachSelection {
  files: Attachment[];
  prisms: PrismPick[];
  kbs: KbDto[];
}

export interface AttachModalProps {
  open: boolean;
  onClose: () => void;
  incognito: boolean;
  catalog: ContextCatalog;
  loading: boolean;
  initialTab?: AttachTab;
  files: readonly Attachment[];
  prismIds: readonly string[];
  kbIds: readonly string[];
  onAttach: (selection: AttachSelection) => void;
}

function matches(needle: string, ...fields: string[]): boolean {
  return needle === "" || fields.some((f) => f.toLowerCase().includes(needle));
}

/** Files and workspace items staged in a frosted studio, attached together in one step. */
export function AttachModal(props: AttachModalProps) {
  const { open, onClose, incognito, catalog, loading } = props;
  return (
    <Modal
      open={open}
      onClose={onClose}
      className="attach-modal"
      title={
        <>
          Add context
          <span className="attach__eyebrow">
            {MAX_ATTACH_FILES} files · {MAX_ATTACH_BYTES / 1000} KB each
          </span>
        </>
      }
    >
      {open ? (
        <AttachStudio {...props} incognito={incognito} catalog={catalog} loading={loading} />
      ) : null}
    </Modal>
  );
}

function AttachStudio({
  incognito,
  catalog,
  loading,
  initialTab = "all",
  files: attachedFiles,
  prismIds: attachedPrisms,
  kbIds: attachedKbs,
  onAttach,
  onClose,
}: AttachModalProps) {
  const [tab, setTab] = useState<AttachTab>(initialTab);
  const [query, setQuery] = useState("");
  const [files, setFiles] = useState<Attachment[]>([...attachedFiles]);
  const [prismIds, setPrismIds] = useState<string[]>([...attachedPrisms]);
  const [kbIds, setKbIds] = useState<string[]>(incognito ? [] : [...attachedKbs]);
  const [errors, setErrors] = useState<string[]>([]);
  const needle = query.trim().toLowerCase();
  const prisms = catalog.prisms.filter((p) => matches(needle, p.title, p.kind));
  const kbs = catalog.kbs.filter((k) => matches(needle, k.name, k.description));
  const selected = files.length + prismIds.length + kbIds.length;
  const show = (t: AttachTab) => tab === "all" || tab === t;

  const addFiles = async (list: FileList | readonly File[] | null) => {
    if (!list || list.length === 0) return;
    const result = await addAttachments(files, [...list]);
    setFiles(result.files);
    setErrors(result.errors);
  };

  const attach = () => {
    onAttach({
      files,
      prisms: catalog.prisms
        .filter((p) => prismIds.includes(p.id))
        .map((p) => ({ id: p.id, title: p.title, kind: p.kind })),
      kbs: catalog.kbs.filter((k) => kbIds.includes(k.id)),
    });
    onClose();
  };

  return (
    <div className="attach">
      <div className="attach__bar">
        <div className="attach__tabs" role="tablist" aria-label="Source">
          {ATTACH_TABS.map((t) => {
            const count =
              t.id === "prisms"
                ? catalog.prisms.length
                : t.id === "knowledge"
                  ? catalog.kbs.length
                  : null;
            return (
              <button
                key={t.id}
                type="button"
                role="tab"
                aria-selected={tab === t.id}
                className="attach__tab"
                onClick={() => setTab(t.id)}
                onKeyDown={(event) => {
                  const step = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
                  if (!step) return;
                  event.preventDefault();
                  const at = ATTACH_TABS.findIndex((x) => x.id === tab);
                  const next = ATTACH_TABS[(at + step + ATTACH_TABS.length) % ATTACH_TABS.length];
                  if (next) setTab(next.id);
                  const sibling = event.currentTarget.parentElement?.children[
                    (at + step + ATTACH_TABS.length) % ATTACH_TABS.length
                  ] as HTMLElement | undefined;
                  sibling?.focus();
                }}
              >
                {t.id === "upload" ? <Glyph name="upload" size={13} /> : null}
                {t.label}
                {count ? <span className="attach__tab-n">{count}</span> : null}
              </button>
            );
          })}
        </div>
        {tab === "upload" ? null : (
          <label className="attach__search">
            <Icon name="search" size={14} />
            <input
              type="search"
              aria-label="Search prisms and knowledge"
              placeholder="Search prisms and knowledge"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </label>
        )}
      </div>

      <div className="attach__scroll">
        {show("upload") ? (
          <Dropzone tall={tab === "upload"} onFiles={(list) => void addFiles(list)} />
        ) : null}
        {errors.length > 0 ? (
          <ul className="attach__errors" role="alert">
            {errors.map((e) => (
              <li key={e}>{e}</li>
            ))}
          </ul>
        ) : null}
        {files.length > 0 && show("upload") ? (
          <Section label="Files" count={files.length}>
            {files.map((f) => (
              <div key={f.name} className="attach-row is-on attach-row--file">
                <span className="attach-row__tile">
                  <Icon name="doc" size={15} />
                </span>
                <span className="attach-row__title">{f.name}</span>
                <span className="attach-row__meta">{formatBytes(f.size)}</span>
                <button
                  type="button"
                  className="attach-row__x"
                  aria-label={`Remove ${f.name}`}
                  onClick={() => setFiles((list) => list.filter((x) => x.name !== f.name))}
                >
                  <Icon name="x" size={13} />
                </button>
              </div>
            ))}
          </Section>
        ) : null}

        {show("prisms") ? (
          <Section label="Prisms" count={prisms.length}>
            {prisms.length === 0 ? (
              <Quiet loading={loading}>{needle ? "No matching prisms" : "No prisms yet"}</Quiet>
            ) : (
              prisms.map((p) => (
                <PickRow
                  key={p.id}
                  checked={prismIds.includes(p.id)}
                  onToggle={() => setPrismIds((ids) => toggleId(ids, p.id))}
                  tile={<Icon name="prism" size={15} />}
                  title={p.title || "Untitled"}
                  kind={prismKindLabel(p.kind)}
                  stamp={shortStamp(p.createdAt)}
                />
              ))
            )}
          </Section>
        ) : null}

        {show("knowledge") ? (
          <Section label="Knowledge" count={kbs.length}>
            {incognito ? (
              <Quiet loading={false}>Knowledge is off in Incognito</Quiet>
            ) : kbs.length === 0 ? (
              <Quiet loading={loading}>
                {needle ? "No matching knowledge" : "No knowledge bases yet"}
              </Quiet>
            ) : (
              kbs.map((k) => (
                <PickRow
                  key={k.id}
                  checked={kbIds.includes(k.id)}
                  onToggle={() => setKbIds((ids) => toggleId(ids, k.id))}
                  tile={<Icon name="doc" size={15} />}
                  title={k.name}
                  kind={`KB · ${k.documentCount} ${k.documentCount === 1 ? "doc" : "docs"}`}
                  stamp={shortStamp(k.createdAt)}
                />
              ))
            )}
          </Section>
        ) : null}
      </div>

      <div className="attach__foot">
        <span className="attach__count" aria-live="polite">
          <PixelIcon glyph="auto" size={12} />
          {selected} selected
        </span>
        <span className="attach__spacer" />
        <Button
          variant="ghost"
          size="sm"
          disabled={selected === 0}
          onClick={() => {
            setFiles([]);
            setPrismIds([]);
            setKbIds([]);
            setErrors([]);
          }}
        >
          Clear
        </Button>
        <Button variant="primary" size="sm" onClick={attach}>
          Attach to chat
        </Button>
      </div>
    </div>
  );
}

function Section({
  label,
  count,
  children,
}: { label: string; count: number; children: ReactNode }) {
  return (
    <section className="attach__section" aria-label={label}>
      <h3 className="attach__label">
        {label}
        <span>{count}</span>
      </h3>
      <div className="attach__rows">{children}</div>
    </section>
  );
}

function Quiet({ loading, children }: { loading: boolean; children: ReactNode }) {
  return <p className="attach__quiet">{loading ? "Loading…" : children}</p>;
}

function PickRow({
  checked,
  onToggle,
  tile,
  title,
  kind,
  stamp,
}: {
  checked: boolean;
  onToggle: () => void;
  tile: ReactNode;
  title: string;
  kind: string;
  stamp: string;
}) {
  return (
    <label className={cx("attach-row", checked && "is-on")}>
      <input type="checkbox" className="attach-row__check" checked={checked} onChange={onToggle} />
      <span className="attach-row__box" aria-hidden="true">
        {checked ? <Icon name="check" size={11} /> : null}
      </span>
      <span className="attach-row__tile">{tile}</span>
      <span className="attach-row__title">{title}</span>
      <span className="attach-row__kind">{kind}</span>
      {stamp ? <span className="attach-row__meta">{stamp}</span> : null}
    </label>
  );
}

function Dropzone({ tall, onFiles }: { tall: boolean; onFiles: (files: FileList | null) => void }) {
  const inputRef = useRef<HTMLInputElement>(null);
  const [over, setOver] = useState(false);
  const onDrop = (event: DragEvent<HTMLDivElement>) => {
    event.preventDefault();
    setOver(false);
    onFiles(event.dataTransfer.files);
  };
  return (
    <div
      className={cx("attach-drop", tall && "attach-drop--tall", over && "is-over")}
      onDragOver={(event) => {
        event.preventDefault();
        setOver(true);
      }}
      onDragLeave={() => setOver(false)}
      onDrop={onDrop}
    >
      <span className="attach-drop__tile" aria-hidden="true">
        <Glyph name="upload" size={18} />
      </span>
      <span className="attach-drop__text">
        <b>
          Drop files here or{" "}
          <button
            type="button"
            className="attach-drop__browse"
            onClick={() => inputRef.current?.click()}
          >
            browse from computer
          </button>
        </b>
        <small>{ATTACH_EXTENSIONS.join(" ")}</small>
      </span>
      <input
        ref={inputRef}
        type="file"
        multiple
        accept={ATTACH_ACCEPT}
        className="sr-only"
        tabIndex={-1}
        aria-label="Upload files"
        onChange={(event) => {
          onFiles(event.target.files);
          event.target.value = "";
        }}
      />
    </div>
  );
}
