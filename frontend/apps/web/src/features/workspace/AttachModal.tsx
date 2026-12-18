import type { KbDto } from "@rantai/api-client";
import { Button, Icon, Modal, PixelIcon, cx } from "@rantai/ui";
import { type DragEvent, type ReactNode, useRef, useState } from "react";
import { AssetPicker, type AssetPickerApi, type AssetProject } from "../assets/AssetPicker";
import type { AssetPick } from "../assets/assetBrowser";
import { TypeTile } from "./AttachmentTile";
import {
  ATTACH_ACCEPT,
  type FileUploader,
  MAX_ATTACH_FILES,
  MAX_ATTACH_MB,
  type StagedFile,
  stagedMeta,
} from "./attachments";
import {
  type ContextCatalog,
  type PrismPick,
  prismKindLabel,
  shortStamp,
  toggleId,
} from "./chatContext";
import { Glyph } from "./glyphs";
import { useStagedFiles } from "./useStagedFiles";
import "./attachModal.css";

/** Human list of what the dropzone takes; the picker's `accept` holds the exact extensions. */
export const ATTACH_FORMATS = `Images, PDF, DOCX, XLSX, PPTX & code/text · up to ${MAX_ATTACH_MB} MB`;

export type AttachTab = "all" | "assets" | "prisms" | "knowledge" | "upload";

export const ATTACH_TABS: readonly { id: AttachTab; label: string }[] = [
  { id: "all", label: "All" },
  { id: "assets", label: "Assets" },
  { id: "prisms", label: "Prisms" },
  { id: "knowledge", label: "Knowledge" },
  { id: "upload", label: "Upload" },
];

export interface AttachSelection {
  files: StagedFile[];
  prisms: PrismPick[];
  kbs: KbDto[];
  assets: AssetPick[];
}

export interface AttachModalProps {
  open: boolean;
  onClose: () => void;
  incognito: boolean;
  catalog: ContextCatalog;
  loading: boolean;
  initialTab?: AttachTab;
  /** The composer's staged files; the modal edits a copy and hands it back on Attach. */
  files: readonly StagedFile[];
  /** Uploads picked files at once; without it only text files are read locally. */
  api?: FileUploader | undefined;
  prismIds: readonly string[];
  kbIds: readonly string[];
  onAttach: (selection: AttachSelection) => void;
  /** Reusable images; the Assets tab is hidden without it. */
  assetApi?: AssetPickerApi | undefined;
  chatId?: string | null;
  project?: AssetProject | null;
  assetPicks?: readonly AssetPick[];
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
            {MAX_ATTACH_FILES} files · {MAX_ATTACH_MB} MB each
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
  api,
  initialTab = "all",
  files: attachedFiles,
  prismIds: attachedPrisms,
  kbIds: attachedKbs,
  onAttach,
  onClose,
  assetApi,
  chatId = null,
  project = null,
  assetPicks: attachedAssets = [],
}: AttachModalProps) {
  const tabs = assetApi ? ATTACH_TABS : ATTACH_TABS.filter((t) => t.id !== "assets");
  const [tab, setTab] = useState<AttachTab>(initialTab);
  const [query, setQuery] = useState("");
  const staged = useStagedFiles({ api, incognito, initial: attachedFiles });
  // Files inherited from the composer may still be uploading there; show their live state.
  const files = staged.files.map((f) => attachedFiles.find((x) => x.id === f.id) ?? f);
  const uploading = files.some((f) => f.status === "uploading");
  const errors = staged.errors;
  const [prismIds, setPrismIds] = useState<string[]>([...attachedPrisms]);
  const [kbIds, setKbIds] = useState<string[]>(incognito ? [] : [...attachedKbs]);
  const [assets, setAssets] = useState<AssetPick[]>(incognito ? [] : [...attachedAssets]);
  const needle = query.trim().toLowerCase();
  const prisms = catalog.prisms.filter((p) => matches(needle, p.title, p.kind));
  const kbs = catalog.kbs.filter((k) => matches(needle, k.name, k.description));
  const selected = files.length + prismIds.length + kbIds.length + assets.length;
  const show = (t: AttachTab) => tab === "all" || tab === t;

  const attach = () => {
    if (uploading) return;
    // Released files now belong to the composer, so closing the modal does not discard them.
    staged.release();
    onAttach({
      files,
      prisms: catalog.prisms
        .filter((p) => prismIds.includes(p.id))
        .map((p) => ({ id: p.id, title: p.title, kind: p.kind })),
      kbs: catalog.kbs.filter((k) => kbIds.includes(k.id)),
      assets,
    });
    onClose();
  };

  return (
    <div className="attach">
      <div className="attach__bar">
        <div className="attach__tabs" role="tablist" aria-label="Source">
          {tabs.map((t) => {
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
                  const at = tabs.findIndex((x) => x.id === tab);
                  const next = tabs[(at + step + tabs.length) % tabs.length];
                  if (next) setTab(next.id);
                  const sibling = event.currentTarget.parentElement?.children[
                    (at + step + tabs.length) % tabs.length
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
              aria-label={
                tab === "assets" ? "Search images by name or role" : "Search prisms and knowledge"
              }
              placeholder={tab === "assets" ? "Search images" : "Search prisms and knowledge"}
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </label>
        )}
      </div>

      <div className="attach__scroll">
        {show("upload") ? <Dropzone tall={tab === "upload"} onFiles={staged.add} /> : null}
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
              <StagedRow key={f.id} file={f} onRemove={() => staged.remove(f.id)} />
            ))}
          </Section>
        ) : null}

        {tab === "assets" && assetApi ? (
          <AssetPicker
            api={assetApi}
            chatId={chatId}
            project={project}
            incognito={incognito}
            query={query}
            picks={assets}
            onPicksChange={setAssets}
          />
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
            staged.clear();
            setPrismIds([]);
            setKbIds([]);
            setAssets([]);
          }}
        >
          Clear
        </Button>
        <Button variant="primary" size="sm" disabled={uploading} onClick={attach}>
          {uploading ? "Uploading…" : "Attach to chat"}
        </Button>
      </div>
    </div>
  );
}

/** A staged file: thumbnail or type tile, then `PDF · 1.2 MB · 4p` once the upload settles. */
function StagedRow({ file: f, onRemove }: { file: StagedFile; onRemove: () => void }) {
  const thumb = f.kind === "image" ? (f.previewUrl ?? f.uploaded?.contentUrl) : undefined;
  return (
    <div
      className={cx(
        "attach-row is-on attach-row--file",
        f.status === "uploading" && "is-uploading",
        f.status === "error" && "is-error",
      )}
      aria-busy={f.status === "uploading"}
    >
      <span className="attach-row__tile attach-row__tile--file">
        {thumb ? <img src={thumb} alt="" /> : <TypeTile name={f.name} kind={f.kind} />}
      </span>
      <span className="attach-row__title">{f.name}</span>
      <span className={cx("attach-row__state", f.status === "error" && "is-error")}>
        {stagedMeta(f)}
      </span>
      <button
        type="button"
        className="attach-row__x"
        aria-label={`Remove ${f.name}`}
        onClick={onRemove}
      >
        <Icon name="x" size={13} />
      </button>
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
        <small>{ATTACH_FORMATS}</small>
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
