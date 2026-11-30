import type { PrismKind, PrismVersionDto } from "@rantai/api-client";
import { Icon, cx } from "@rantai/ui";
import { type FormEvent, useEffect, useRef, useState } from "react";
import { Popover } from "./CanvasMenus";
import { CanvasGlyph, KIND_GLYPHS } from "./canvasGlyphs";
import { VIEWPORTS, type ViewportId, hasViewports } from "./prismRuntime";
import { HUMAN_KIND_LABELS } from "./prismTemplates";
import "./prismTitleMenu.css";

const VIEWPORT_GLYPH = { desktop: "monitor", tablet: "tablet", mobile: "phone" } as const;

export interface PrismTitleMenuProps {
  title: string;
  kind: PrismKind;
  version: number;
  versions: readonly PrismVersionDto[];
  viewport: ViewportId;
  activeTab: "preview" | "code" | "diff";
  copied: boolean;
  onRename: (nextTitle: string) => Promise<void>;
  onSelectVersion: (v: number) => void;
  onSelectViewport: (vp: ViewportId) => void;
  onSelectDiff: () => void;
  onOpenShare: (tab: "share" | "export") => void;
  onCopySource: () => void;
  onDuplicate: () => void;
  onExpand?: (() => void) | undefined;
  onClose?: (() => void) | undefined;
  onDelete?: (() => void) | undefined;
}

/** Claude-style title pill (click title to inline rename, chevron opens consolidated menu). */
export function PrismTitleMenu({
  title,
  kind,
  version,
  versions,
  viewport,
  activeTab,
  copied,
  onRename,
  onSelectVersion,
  onSelectViewport,
  onSelectDiff,
  onOpenShare,
  onCopySource,
  onDuplicate,
  onExpand,
  onClose,
  onDelete,
}: PrismTitleMenuProps) {
  const [menuOpen, setMenuOpen] = useState(false);
  const [renaming, setRenaming] = useState(false);
  const [draft, setDraft] = useState(title);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    setDraft(title);
  }, [title]);

  useEffect(() => {
    if (!renaming) return;
    inputRef.current?.focus();
    inputRef.current?.select();
  }, [renaming]);

  const commitRename = async (e?: FormEvent) => {
    e?.preventDefault();
    const cleaned = draft.trim();
    setRenaming(false);
    if (!cleaned || cleaned === title) {
      setDraft(title);
      return;
    }
    await onRename(cleaned);
  };

  const latestNum = versions.at(-1)?.version ?? version;

  return (
    <Popover
      open={menuOpen}
      onClose={() => setMenuOpen(false)}
      anchor={
        <div className={cx("pc-titlepill", menuOpen && "pc-titlepill--open")}>
          {renaming ? (
            <form onSubmit={(e) => void commitRename(e)}>
              <input
                ref={inputRef}
                type="text"
                className="pc-titlepill__input"
                aria-label="Rename Prism"
                value={draft}
                maxLength={200}
                onChange={(e) => setDraft(e.target.value)}
                onBlur={() => void commitRename()}
                onKeyDown={(e) => {
                  if (e.key === "Escape") {
                    setDraft(title);
                    setRenaming(false);
                  }
                }}
              />
            </form>
          ) : (
            <button
              type="button"
              className="pc-titlepill__name"
              title="Click to rename"
              aria-label={`Rename ${title}`}
              onClick={() => {
                setMenuOpen(false);
                setDraft(title);
                setRenaming(true);
              }}
            >
              <CanvasGlyph name={KIND_GLYPHS[kind]} size={14} />
              <span className="pc-titlepill__text">{title}</span>
              {versions.length > 1 ? (
                <span className="pc-titlepill__ver rai-mono">v{version}</span>
              ) : null}
            </button>
          )}
          <button
            type="button"
            className="pc-titlepill__chev"
            aria-label="Prism menu"
            aria-haspopup="menu"
            aria-expanded={menuOpen}
            onClick={() => setMenuOpen((v) => !v)}
          >
            <Icon name="chevron-down" size={13} />
          </button>
        </div>
      }
    >
      <div className="pc-tmenu" role="menu" aria-label="Prism options">
        <div className="pc-tmenu__meta">
          {HUMAN_KIND_LABELS[kind]} · <span className="rai-mono">v{version}</span>
        </div>

        <button
          type="button"
          role="menuitem"
          className="pc-tmenu__row"
          onClick={() => {
            setMenuOpen(false);
            onOpenShare("share");
          }}
        >
          <CanvasGlyph name="share" size={14} />
          <span>Share</span>
        </button>

        <button
          type="button"
          role="menuitem"
          className="pc-tmenu__row"
          onClick={() => {
            setMenuOpen(false);
            onOpenShare("export");
          }}
        >
          <CanvasGlyph name="download" size={14} />
          <span>Export</span>
        </button>

        <button
          type="button"
          role="menuitem"
          className="pc-tmenu__row"
          onClick={() => {
            setMenuOpen(false);
            onCopySource();
          }}
        >
          <Icon name={copied ? "check" : "copy"} size={14} />
          <span>{copied ? "Copied source" : "Copy source"}</span>
        </button>

        <hr className="pc-tmenu__sep" />

        <button
          type="button"
          role="menuitem"
          className="pc-tmenu__row"
          onClick={() => {
            setMenuOpen(false);
            setDraft(title);
            setRenaming(true);
          }}
        >
          <CanvasGlyph name="pencil" size={14} />
          <span>Rename</span>
        </button>

        <button
          type="button"
          role="menuitem"
          className="pc-tmenu__row"
          onClick={() => {
            setMenuOpen(false);
            onDuplicate();
          }}
        >
          <Icon name="copy" size={14} />
          <span>Duplicate</span>
        </button>

        <button
          type="button"
          role="menuitem"
          className="pc-tmenu__row"
          onClick={() => {
            setMenuOpen(false);
            onSelectDiff();
          }}
        >
          <CanvasGlyph name="diff" size={14} />
          <span className="pc-tmenu__grow">Compare diff</span>
          {activeTab === "diff" ? <Icon name="check" size={13} /> : null}
        </button>

        {onExpand ? (
          <button
            type="button"
            role="menuitem"
            className="pc-tmenu__row"
            onClick={() => {
              setMenuOpen(false);
              onExpand();
            }}
          >
            <CanvasGlyph name="expand" size={14} />
            <span>Open in Studio</span>
          </button>
        ) : null}

        {versions.length > 1 ? (
          <>
            <hr className="pc-tmenu__sep" />
            <div className="pc-tmenu__sec">
              <span className="pc-tmenu__label">Version</span>
              <div className="pc-tmenu__pills">
                {[...versions].reverse().map((v) => (
                  <button
                    key={v.id}
                    type="button"
                    className="pc-tmenu__pill rai-mono"
                    aria-pressed={v.version === version}
                    onClick={() => {
                      setMenuOpen(false);
                      onSelectVersion(v.version);
                    }}
                  >
                    v{v.version}
                    {v.version === latestNum ? " · Latest" : ""}
                  </button>
                ))}
              </div>
            </div>
          </>
        ) : null}

        {hasViewports(kind) ? (
          <>
            <hr className="pc-tmenu__sep" />
            <div className="pc-tmenu__sec">
              <span className="pc-tmenu__label">Viewport</span>
              <div className="pc-tmenu__pills">
                {VIEWPORTS.map((vp) => (
                  <button
                    key={vp.id}
                    type="button"
                    className="pc-tmenu__pill"
                    aria-pressed={viewport === vp.id}
                    aria-label={vp.label}
                    onClick={() => {
                      setMenuOpen(false);
                      onSelectViewport(vp.id);
                    }}
                  >
                    <CanvasGlyph name={VIEWPORT_GLYPH[vp.id]} size={12} />
                    <span>{vp.id.charAt(0).toUpperCase() + vp.id.slice(1)}</span>
                  </button>
                ))}
              </div>
            </div>
          </>
        ) : null}

        {onClose || onDelete ? <hr className="pc-tmenu__sep" /> : null}

        {onClose ? (
          <button
            type="button"
            role="menuitem"
            className="pc-tmenu__row"
            onClick={() => {
              setMenuOpen(false);
              onClose();
            }}
          >
            <Icon name="x" size={14} />
            <span>Close tab</span>
          </button>
        ) : null}

        {onDelete ? (
          <button
            type="button"
            role="menuitem"
            className="pc-tmenu__row pc-tmenu__row--danger"
            onClick={() => {
              setMenuOpen(false);
              onDelete();
            }}
          >
            <CanvasGlyph name="trash" size={14} />
            <span>Delete</span>
          </button>
        ) : null}
      </div>
    </Popover>
  );
}
