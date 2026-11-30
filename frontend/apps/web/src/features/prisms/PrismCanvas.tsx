import type { PrismDetailDto, PrismVersionDto, RantaiApi } from "@rantai/api-client";
import { Button, Icon, cx } from "@rantai/ui";
import { type ReactNode, useEffect, useState } from "react";
import "./prismCanvas.css";
import { DownloadMenu, type MenuItem, Popover } from "./CanvasMenus";
import { PrismCommentDrawer } from "./PrismCommentDrawer";
import { PrismPreview } from "./PrismPreview";
import { SharePopover } from "./SharePopover";
import { CodeView, DiffView } from "./SourceViews";
import { copyText } from "./StudioPanels";
import { downloadBlob, downloadText, printWithClass, svgToPngBlob } from "./canvasFiles";
import { CanvasGlyph, KIND_GLYPHS } from "./canvasGlyphs";
import {
  type CommentThread,
  buildCommentsFixPayload,
  commentedLineCounts,
  previewPinsForVersion,
} from "./prismComments";
import { asPrismKind, latestVersion } from "./prismModel";
import {
  type FixRequest,
  VIEWPORTS,
  type ViewportId,
  codeLanguageOf,
  downloadName,
  hasViewports,
  isFrameKind,
  loadRenderedHtml,
  sourceExtension,
} from "./prismRuntime";
import { HUMAN_KIND_LABELS } from "./prismTemplates";
import { usePrismComments } from "./usePrismComments";

export type CanvasTab = "preview" | "code" | "diff";

const TABS: readonly { id: CanvasTab; label: string }[] = [
  { id: "preview", label: "Preview" },
  { id: "code", label: "Code" },
  { id: "diff", label: "Diff" },
];

const VIEWPORT_GLYPH = { desktop: "monitor", tablet: "tablet", mobile: "phone" } as const;

export interface PrismCanvasProps {
  api: RantaiApi;
  detail: PrismDetailDto;
  /** The version on screen; falls back to the latest when it is missing. */
  selected: number | null;
  onSelect: (version: number) => void;
  /** `pane` sits beside a chat (Expand + Close); `studio` fills the Prism page. */
  mode: "pane" | "studio";
  initialTab?: CanvasTab;
  initialViewport?: ViewportId;
  onClose?: (() => void) | undefined;
  onExpand?: (() => void) | undefined;
  onFix?: ((req: FixRequest) => void) | undefined;
  fileUrl?: ((contentUrl: string) => string) | undefined;
  /** Extra controls at the end of the toolbar (the studio's Delete). */
  actions?: ReactNode;
}

/** Ascending versions, so the stepper and Diff can find neighbours. */
export function sortedVersions(detail: PrismDetailDto): PrismVersionDto[] {
  return [...detail.versions].sort((a, b) => a.version - b.version);
}

export function previousVersion(
  versions: readonly PrismVersionDto[],
  version: number,
): PrismVersionDto | null {
  let best: PrismVersionDto | null = null;
  for (const v of versions)
    if (v.version < version && (!best || v.version > best.version)) best = v;
  return best;
}

/** The unified Prism surface: toolbar, live preview, source and diff for one exact version. */
export function PrismCanvas({
  api,
  detail,
  selected,
  onSelect,
  mode,
  initialTab = "preview",
  initialViewport = "desktop",
  onClose,
  onExpand,
  onFix,
  fileUrl,
  actions,
}: PrismCanvasProps) {
  const [tab, setTab] = useState<CanvasTab>(initialTab);
  const [previewMounted, setPreviewMounted] = useState(initialTab === "preview");
  const [viewport, setViewport] = useState<ViewportId>(initialViewport);
  const [versionsOpen, setVersionsOpen] = useState(false);
  const [sharing, setSharing] = useState(false);
  const [commentsOpen, setCommentsOpen] = useState(false);
  const [commentMode, setCommentMode] = useState(false);
  const [consoleErrors, setConsoleErrors] = useState<readonly string[]>([]);
  const [copied, setCopied] = useState(false);
  const [captured, setCaptured] = useState<{ key: string; svg: string } | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const { prism } = detail;
  const kind = asPrismKind(prism.kind);
  const versions = sortedVersions(detail);
  const latest = latestVersion(detail);
  const current = versions.find((v) => v.version === selected) ?? latest;
  const version = current?.version ?? 0;
  const body = current?.bodyContent ?? "";
  const prev = current ? previousVersion(versions, current.version) : null;
  const language = kind === "code" ? codeLanguageOf(body) : null;
  const ext = sourceExtension(kind, language);
  const index = versions.findIndex((v) => v.version === version);
  // A captured Mermaid SVG belongs to the one version that drew it.
  const svgKey = `${prism.id}:${version}`;
  const svg = captured?.key === svgKey ? captured.svg : null;

  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 1600);
    return () => clearTimeout(t);
  }, [copied]);
  useEffect(() => {
    if (!notice) return;
    const t = setTimeout(() => setNotice(null), 3200);
    return () => clearTimeout(t);
  }, [notice]);

  const cmt = usePrismComments(api, prism.id, version, setNotice);
  const canPinPreview = isFrameKind(kind);
  const previewPins = previewPinsForVersion(cmt.comments, version);
  const codeLineCounts = commentedLineCounts(cmt.comments);

  const askAiFixComments = (threads: readonly CommentThread[]) => {
    if (!onFix || threads.length === 0) return;
    const payload = buildCommentsFixPayload(prism.title, kind, version, threads, consoleErrors);
    setCommentMode(false);
    onFix({
      prismId: prism.id,
      title: prism.title,
      kind,
      version,
      error: payload,
      mode: "comments",
    });
    setNotice(
      threads.length === 1
        ? "Sent comment to AI to fix…"
        : `Sent ${threads.length} comments to AI to fix…`,
    );
  };

  const fix = onFix
    ? (error: string) =>
        onFix({ prismId: prism.id, title: prism.title, kind, version, error, mode: "error" })
    : undefined;
  const png = (source: string) =>
    svgToPngBlob(source).then(
      (blob) => downloadBlob(downloadName(prism.title, version, "png"), blob),
      () => setNotice("This graphic can't be rasterised here; download the SVG instead."),
    );
  const downloads: MenuItem[] = [
    {
      id: "source",
      label: "Source",
      hint: `.${ext}`,
      run: () => downloadText(downloadName(prism.title, version, ext), body),
    },
  ];
  if (kind === "svg" || (kind === "mermaid" && svg)) {
    const source = kind === "svg" ? body : (svg ?? "");
    downloads.push(
      {
        id: "svg",
        label: "SVG image",
        hint: ".svg",
        run: () => downloadText(downloadName(prism.title, version, "svg"), source, "image/svg+xml"),
      },
      { id: "png", label: "PNG image", hint: ".png", run: () => png(source) },
    );
  }
  if (kind === "react" || kind === "html" || kind === "mermaid" || kind === "deck") {
    downloads.push({
      id: "html",
      label: "Standalone HTML",
      hint: ".html",
      run: () =>
        loadRenderedHtml(api, prism.id, version).then(
          (html) => downloadText(downloadName(prism.title, version, "html"), html, "text/html"),
          () => setNotice("Couldn't build the standalone HTML."),
        ),
    });
  }
  if (kind === "markdown") {
    downloads.push({
      id: "print",
      label: "Print or save as PDF",
      run: () => printWithClass("pc-printing"),
    });
  }

  return (
    <section
      className={cx("pc", `pc--${mode}`)}
      aria-label={`${prism.title} canvas`}
      data-kind={kind}
      data-version={version}
    >
      <header className="pc-bar">
        <div className="pc-bar__id">
          {mode === "pane" ? (
            <>
              <span className="pc-kind" title={HUMAN_KIND_LABELS[kind]}>
                <CanvasGlyph name={KIND_GLYPHS[kind]} size={14} />
              </span>
              <div className="pc-bar__titles">
                <span className="pc-bar__title">{prism.title}</span>
                <span className="pc-bar__kind">{HUMAN_KIND_LABELS[kind]}</span>
              </div>
            </>
          ) : null}
          <fieldset className="pc-stepper">
            <legend className="sr-only">Versions</legend>
            <button
              type="button"
              className="pc-stepper__btn"
              aria-label="Previous version"
              disabled={index <= 0}
              onClick={() => {
                const v = versions[index - 1];
                if (v) onSelect(v.version);
              }}
            >
              <Icon name="chevron-left" size={13} />
            </button>
            <Popover
              open={versionsOpen}
              onClose={() => setVersionsOpen(false)}
              className="pc-stepper__pop"
              anchor={
                <button
                  type="button"
                  className="pc-stepper__trigger rai-mono"
                  aria-label="Version"
                  aria-haspopup="menu"
                  aria-expanded={versionsOpen}
                  onClick={() => setVersionsOpen((v) => !v)}
                >
                  <span>v{version}</span>
                  <Icon name="chevron-down" size={12} />
                </button>
              }
            >
              <div
                className="pc-menu pc-menu--left pc-menu--versions"
                role="menu"
                aria-label="Versions"
              >
                {[...versions].reverse().map((v) => {
                  const isCurrent = v.version === version;
                  const isLatest = v.version === latest?.version;
                  return (
                    <button
                      key={v.id}
                      type="button"
                      role="menuitemradio"
                      aria-checked={isCurrent}
                      className={cx("pc-menu__item", isCurrent && "pc-menu__item--active")}
                      onClick={() => {
                        setVersionsOpen(false);
                        onSelect(v.version);
                      }}
                    >
                      <span className="pc-menu__ver">
                        <span className="rai-mono">v{v.version}</span>
                        {isLatest ? <span className="pc-menu__badge">Latest</span> : null}
                      </span>
                      {isCurrent ? <Icon name="check" size={13} /> : null}
                    </button>
                  );
                })}
              </div>
            </Popover>
            <button
              type="button"
              className="pc-stepper__btn"
              aria-label="Next version"
              disabled={index < 0 || index >= versions.length - 1}
              onClick={() => {
                const v = versions[index + 1];
                if (v) onSelect(v.version);
              }}
            >
              <Icon name="chevron-right" size={13} />
            </button>
          </fieldset>
        </div>

        <div className="pc-tabs" role="tablist" aria-label="View">
          {TABS.map((t) => (
            <button
              key={t.id}
              type="button"
              role="tab"
              aria-selected={tab === t.id}
              className="pc-tab"
              onClick={() => {
                if (t.id === "preview") setPreviewMounted(true);
                setTab(t.id);
              }}
            >
              {t.label}
            </button>
          ))}
        </div>

        <div className="pc-bar__tools">
          {hasViewports(kind) && tab === "preview" ? (
            <fieldset className="pc-seg pc-viewports">
              <legend className="sr-only">Viewport</legend>
              {VIEWPORTS.map((v) => (
                <button
                  key={v.id}
                  type="button"
                  aria-pressed={viewport === v.id}
                  aria-label={v.label}
                  title={v.label}
                  className="pc-seg__btn pc-seg__btn--icon"
                  onClick={() => setViewport(v.id)}
                >
                  <CanvasGlyph name={VIEWPORT_GLYPH[v.id]} size={14} />
                </button>
              ))}
            </fieldset>
          ) : null}
          <Button
            size="sm"
            variant="ghost"
            iconOnly
            aria-label={copied ? "Copied" : "Copy source"}
            title="Copy source"
            icon={<Icon name={copied ? "check" : "copy"} size={14} />}
            onClick={() => void copyText(body).then(setCopied)}
          />
          <Button
            size="sm"
            variant={commentsOpen || commentMode ? "secondary" : "ghost"}
            aria-label="Comments"
            aria-pressed={commentsOpen}
            title="Comments & AI feedback"
            icon={<CanvasGlyph name="comment" size={14} />}
            onClick={() => {
              setCommentsOpen((v) => {
                if (v) setCommentMode(false);
                return !v;
              });
            }}
          >
            {cmt.openCount > 0 ? <span className="pc-cmt__badge">{cmt.openCount}</span> : null}
          </Button>
          <DownloadMenu items={downloads} />
          <Popover
            open={sharing}
            onClose={() => setSharing(false)}
            className="pz-share-anchor"
            anchor={
              <Button
                size="sm"
                variant="secondary"
                disabled={!current}
                aria-expanded={sharing}
                icon={<CanvasGlyph name="share" size={13} />}
                onClick={() => setSharing((v) => !v)}
              >
                Share
              </Button>
            }
          >
            <SharePopover
              key={`${prism.id}:${version}`}
              api={api}
              prismId={prism.id}
              version={version}
              title={prism.title}
              kind={kind}
              exports={downloads}
              onClose={() => setSharing(false)}
            />
          </Popover>
          {onExpand ? (
            <Button
              size="sm"
              variant="ghost"
              iconOnly
              aria-label="Expand to Studio"
              title="Expand to Studio"
              icon={<CanvasGlyph name="expand" size={14} />}
              onClick={onExpand}
            />
          ) : null}
          {actions}
          {onClose ? (
            <Button
              size="sm"
              variant="ghost"
              iconOnly
              aria-label="Close canvas"
              title="Close"
              icon={<Icon name="x" size={15} />}
              onClick={onClose}
            />
          ) : null}
        </div>
      </header>
      {notice ? (
        <output className="pc-notice" aria-live="polite">
          {notice}
        </output>
      ) : null}

      <div className="pc-body" role="tabpanel" aria-label={TABS.find((t) => t.id === tab)?.label}>
        {!current ? (
          <p className="pc-empty">This Prism has no saved versions yet.</p>
        ) : (
          <div className="pc-stage-wrap">
            <div className="pc-stage-main">
              {previewMounted ? (
                <div
                  className={cx("pc-preview-host", tab !== "preview" && "pc-preview-host--hidden")}
                  aria-hidden={tab !== "preview" || undefined}
                >
                  <PrismPreview
                    key={prism.id}
                    api={api}
                    prismId={prism.id}
                    version={version}
                    kind={kind}
                    title={prism.title}
                    body={body}
                    language={language ?? undefined}
                    viewport={viewport}
                    onFix={fix}
                    onSvg={(drawn) => setCaptured({ key: svgKey, svg: drawn })}
                    fileUrl={fileUrl}
                    commentMode={commentMode && tab === "preview"}
                    pins={previewPins}
                    activeCommentId={cmt.activeId}
                    onPickAnchor={(anchor) => {
                      cmt.setPendingAnchor(anchor);
                      setCommentMode(false);
                      setCommentsOpen(true);
                    }}
                    onSelectPin={(cid) => {
                      cmt.setActiveId(cid);
                      setCommentsOpen(true);
                    }}
                    onCancelPick={() => setCommentMode(false)}
                    onErrorsChange={setConsoleErrors}
                  />
                </div>
              ) : null}
              {tab === "code" ? (
                <CodeView
                  body={body}
                  label={`${prism.title} v${version} source`}
                  commentedLines={codeLineCounts}
                  onCommentLine={(line, codeSnippet) => {
                    cmt.setPendingAnchor({
                      kind: "code_line",
                      anchor: { lineStart: line, lineEnd: line, codeSnippet },
                    });
                    setCommentsOpen(true);
                  }}
                />
              ) : tab === "diff" ? (
                <DiffView
                  before={prev?.bodyContent ?? null}
                  after={body}
                  fromLabel={prev ? `v${prev.version}` : ""}
                  toLabel={`v${version}`}
                />
              ) : null}
            </div>
            {commentsOpen ? (
              <PrismCommentDrawer
                comments={cmt.comments}
                version={version}
                canResolve={cmt.canResolve}
                canFixWithAi={Boolean(onFix)}
                currentUserId={cmt.currentUserId}
                activeCommentId={cmt.activeId}
                pendingAnchor={cmt.pendingAnchor}
                commentMode={commentMode}
                canPinPreview={canPinPreview}
                busy={cmt.busy}
                onSelectComment={(c) => {
                  cmt.setActiveId(c.id);
                  if (c.version !== version) onSelect(c.version);
                  if (c.anchorKind === "code_line") setTab("code");
                  else if (c.anchorKind === "element" || c.anchorKind === "text") {
                    setPreviewMounted(true);
                    setTab("preview");
                  }
                }}
                onClearAnchor={() => cmt.setPendingAnchor(null)}
                onTogglePinMode={() => {
                  setPreviewMounted(true);
                  setTab("preview");
                  setCommentMode((v) => !v);
                }}
                onCreate={cmt.create}
                onSetStatus={cmt.setStatus}
                onDelete={cmt.remove}
                onAskAiFix={askAiFixComments}
                onClose={() => {
                  setCommentsOpen(false);
                  setCommentMode(false);
                }}
              />
            ) : null}
          </div>
        )}
      </div>
    </section>
  );
}
