import type { PrismDetailDto, RantaiApi } from "@rantai/api-client";
import { Button, Icon, cx } from "@rantai/ui";
import { type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import "./prismCanvas.css";
import { Popover } from "./CanvasMenus";
import { CheckNote } from "./CheckNote";
import { OldVersionFix } from "./OldVersionFix";
import { PrismCommentDrawer } from "./PrismCommentDrawer";
import { PrismPreview } from "./PrismPreview";
import { PrismTitleMenu } from "./PrismTitleMenu";
import { previousVersion, sortedVersions } from "./prismVersions";
export { previousVersion, sortedVersions } from "./prismVersions";
import { SharePopover } from "./SharePopover";
import { CodeView, DiffView } from "./SourceViews";
import { copyText } from "./StudioPanels";
import { canvasDownloads } from "./canvasDownloads";
import { CanvasGlyph } from "./canvasGlyphs";
import { useFocusReturn } from "./focusReturn";
import { MotionReviewPanel } from "./motion/MotionReviewPanel";
import { MotionSavedCompare } from "./motion/MotionSavedCompare";
import { useMotionEngine } from "./motion/engine";
import { MotionExportPanel } from "./motion/export/MotionExportPanel";
import type { IdentityRefreshControl } from "./motion/identityRefresh";
import { motionMedia } from "./motion/media";
import { filterCounts } from "./motion/reviewModel";
import { useSavedCompareLeave } from "./motion/savedCompareLeave";
import { loadMotionSwitches } from "./motion/switches";
import { useMotionReview } from "./motion/useMotionReview";
import { loadedPlayerIdentity } from "./motion/versionIdentity";
import { createVersionIdentityAdapter } from "./motion/versionIdentityAdapter";
import { duplicatePrism, renamePrism } from "./prismCanvasActions";
import {
  type CommentThread,
  commentedLineCounts,
  needsReview,
  prepareCommentsFixForVersion,
  previewPinsForVersion,
} from "./prismComments";
import { asPrismKind, latestVersion } from "./prismModel";
import {
  type FixRequest,
  VIEWPORTS,
  type ViewportId,
  codeLanguageOf,
  hasViewports,
  isFrameKind,
  needsVersionChoice,
  sourceExtension,
  themedSvg,
} from "./prismRuntime";
import { usePrismComments } from "./usePrismComments";

export type CanvasTab = "preview" | "code" | "diff";
const PRIMARY_TABS: readonly { id: CanvasTab; label: string }[] = [
  { id: "preview", label: "Preview" },
  { id: "code", label: "Code" },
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
  /** A film's review drawer opened or closed, so the studio can give the film the room. */
  onReviewOpenChange?: ((open: boolean) => void) | undefined;
  /** Bounded identity refresh state for the displayed Motion version, when pending. */
  identityRefresh?: IdentityRefreshControl | undefined;
  /**
   * The Prism changed on the server (a version saved here, or a newer one found): fetch it again
   * and show `select`, or the latest version when it is null.
   */
  onVersionsChanged?: ((select: number | null) => void) | undefined;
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
  onReviewOpenChange,
  identityRefresh,
  onVersionsChanged,
}: PrismCanvasProps) {
  const [tab, setTab] = useState<CanvasTab>(initialTab);
  const [previewMounted, setPreviewMounted] = useState(initialTab === "preview");
  const previewHost = useRef<HTMLDivElement>(null);
  const leaveSavedCompare = useSavedCompareLeave(previewHost, tab, setTab, () =>
    setPreviewMounted(true),
  );
  const [viewport, setViewport] = useState<ViewportId>(initialViewport);
  const [sharing, setSharing] = useState(false);
  const [shareTab, setShareTab] = useState<"share" | "export">("share");
  const [commentsOpen, setCommentsOpen] = useState(false);
  const [commentMode, setCommentMode] = useState(false);
  const [consoleErrors, setConsoleErrors] = useState<readonly string[]>([]);
  const [copied, setCopied] = useState(false);
  const [captured, setCaptured] = useState<{ key: string; svg: string } | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  /** A fix asked for on an older version, waiting for the person to pick which one to fix. */
  const [oldFix, setOldFix] = useState<{
    request: FixRequest;
    threads?: readonly CommentThread[];
  } | null>(null);
  const { prism } = detail;
  const [displayTitle, setDisplayTitle] = useState(prism.title);
  useEffect(() => {
    setDisplayTitle(prism.title);
  }, [prism.title]);
  const kind = asPrismKind(prism.kind);
  const versions = useMemo(() => sortedVersions(detail), [detail]);
  const latest = latestVersion(detail);
  const current = versions.find((v) => v.version === selected) ?? latest;
  const version = current?.version ?? 0;
  const body = current?.bodyContent ?? "";
  // An image carries its own theme; the source stays exactly as it was written.
  const graphic = kind === "svg" ? themedSvg(body, current?.resolvedTheme) : body;
  const prev = current ? previousVersion(versions, current.version) : null;
  const language = kind === "code" ? codeLanguageOf(body, current?.entryFile) : null;
  const ext = sourceExtension(kind, language);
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
  const motion = kind === "motion";
  const engine = useMotionEngine();
  const identity = createVersionIdentityAdapter({
    versions,
    loaded: loadedPlayerIdentity(engine),
    mediaFor: motion ? (v) => motionMedia(api, prism.id, v) : undefined,
    refreshFor: (v) => (v === version ? identityRefresh : undefined),
  });
  // The workspace's Motion switches; an invite page learns them only from refusals.
  useEffect(() => {
    if (motion) void loadMotionSwitches(api);
  }, [api, motion]);
  const reviewOpen = motion && commentsOpen;
  const commentsToggle = useRef<HTMLButtonElement>(null);
  // Closing the drawer returns focus to what opened it, or to its toggle if that is gone.
  useFocusReturn(commentsOpen, () => commentsToggle.current);
  useEffect(() => onReviewOpenChange?.(reviewOpen), [reviewOpen, onReviewOpenChange]);
  const review = useMotionReview({
    enabled: motion,
    api,
    prismId: prism.id,
    version,
    versions: detail.versions,
    cmt,
    onSelectVersion: onSelect,
    announce: setNotice,
    reveal: () => setCommentsOpen(true),
    showLatest: () => onVersionsChanged?.(null),
    saved: (v) => onVersionsChanged?.(v.version),
  });
  const previewActive = tab === "preview";
  // A hidden preview tab never leaves the comparison mounted as if it could verify or accept.
  useEffect(() => {
    if (!motion || !review.revise.comparing) return;
    review.revise.setCompareVisible(previewActive);
  }, [motion, previewActive, review.revise.comparing, review.revise.setCompareVisible]);
  const canPinPreview = isFrameKind(kind);
  const previewPins = previewPinsForVersion(cmt.comments, version);
  const codeLineCounts = commentedLineCounts(cmt.comments);
  const unplaced = new Set(
    cmt.comments.filter((c) => needsReview(c, kind, version, body)).map((c) => c.id),
  );

  const head = latest?.version ?? 0;
  /** An edit of an older version would silently drop what is current; the person decides. */
  const requestFix = (req: FixRequest, threads?: readonly CommentThread[]): boolean => {
    if (!onFix) return false;
    if (needsVersionChoice(req, head)) {
      setOldFix(threads ? { request: req, threads } : { request: req });
      return false;
    }
    onFix(req);
    return true;
  };
  // A choice made for one version means nothing once another is shown.
  // biome-ignore lint/correctness/useExhaustiveDependencies: resets when the shown version changes
  useEffect(() => setOldFix(null), [prism.id, version]);

  const askAiFixComments = (threads: readonly CommentThread[]) => {
    if (!onFix || threads.length === 0) return;
    const prepared = prepareCommentsFixForVersion(
      prism.title,
      kind,
      version,
      body,
      threads,
      consoleErrors,
    );
    if (!prepared.payload) {
      setNotice(
        `Couldn't place ${threads.length === 1 ? "that comment" : "those comments"} on v${version}. Re-pin first.`,
      );
      return;
    }
    setCommentMode(false);
    const sent = requestFix(
      {
        prismId: prism.id,
        title: prism.title,
        kind,
        version,
        owned: prism.ownedByMe ?? false,
        error: prepared.payload,
        mode: "comments",
      },
      prepared.placeable,
    );
    if (!sent) return;
    setNotice(
      prepared.placeable.length === 1
        ? "Sent comment to AI to fix…"
        : `Sent ${prepared.placeable.length} comments to AI to fix…`,
    );
  };

  const fix = onFix
    ? (error: string) =>
        requestFix({
          prismId: prism.id,
          title: prism.title,
          kind,
          version,
          owned: prism.ownedByMe ?? false,
          error,
          mode: "error",
        })
    : undefined;
  const downloads = canvasDownloads({
    api,
    prismId: prism.id,
    title: prism.title,
    kind,
    version,
    body,
    graphic,
    svg,
    ext,
    notify: setNotice,
  });

  const rename = (nextTitle: string) =>
    renamePrism(api, prism.id, displayTitle, nextTitle, setDisplayTitle, setNotice);
  const duplicate = () => duplicatePrism(api, prism.id, displayTitle, version, setNotice, onExpand);

  const openShareTab = (next: "share" | "export") => {
    setShareTab(next);
    setSharing(true);
  };

  const visibleTabs =
    tab === "diff" ? [...PRIMARY_TABS, { id: "diff" as const, label: "Diff" }] : PRIMARY_TABS;

  return (
    <section
      className={cx("pc", `pc--${mode}`)}
      aria-label={`${displayTitle} canvas`}
      data-kind={kind}
      data-version={version}
    >
      <header className="pc-bar">
        <div className="pc-bar__id">
          <PrismTitleMenu
            title={displayTitle}
            kind={kind}
            version={version}
            versions={versions}
            activeTab={tab}
            copied={copied}
            onRename={rename}
            onSelectVersion={onSelect}
            onSelectDiff={() => setTab("diff")}
            onOpenShare={openShareTab}
            onCopySource={() => void copyText(body).then(setCopied)}
            onDuplicate={duplicate}
            onExpand={onExpand}
            onClose={onClose}
          />
        </div>

        <div className="pc-tabs" role="tablist" aria-label="View">
          {visibleTabs.map((t) => (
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
            ref={commentsToggle}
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
                onClick={() => {
                  setShareTab("share");
                  setSharing((v) => !v);
                }}
              >
                Share
              </Button>
            }
          >
            <SharePopover
              key={`${prism.id}:${version}:${shareTab}`}
              api={api}
              prismId={prism.id}
              version={version}
              title={displayTitle}
              kind={kind}
              exports={downloads}
              initialTab={shareTab}
              onClose={() => setSharing(false)}
              serverExport={
                // Rendering a new video needs edit access (§7); viewers keep the local downloads.
                motion && cmt.canResolve ? (
                  <MotionExportPanel api={api} prismId={prism.id} version={version} />
                ) : null
              }
            />
          </Popover>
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
      {current ? <CheckNote prism={prism} version={current} onFix={fix} /> : null}
      {oldFix && onFix ? (
        <OldVersionFix
          version={oldFix.request.version}
          head={head}
          onFixHead={() => {
            if (oldFix.threads) {
              const prepared = prepareCommentsFixForVersion(
                prism.title,
                kind,
                head,
                latest?.bodyContent ?? "",
                oldFix.threads,
              );
              setOldFix(null);
              if (!prepared.payload) {
                setNotice(
                  prepared.skipped.length === 1
                    ? `That comment couldn't be placed on v${head}. Re-pin it on v${head} first.`
                    : `None of those comments could be placed on v${head}. Re-pin them on v${head} first.`,
                );
                return;
              }
              onFix({ ...oldFix.request, version: head, error: prepared.payload });
              setNotice(
                prepared.skipped.length > 0
                  ? `Sent ${prepared.placeable.length} comment${prepared.placeable.length === 1 ? "" : "s"} to AI for v${head} (${prepared.skipped.length} couldn't be placed and ${prepared.skipped.length === 1 ? "was" : "were"} skipped).`
                  : prepared.placeable.length === 1
                    ? "Sent comment to AI to fix…"
                    : `Sent ${prepared.placeable.length} comments to AI to fix…`,
              );
              return;
            }
            onFix({ ...oldFix.request, version: head });
            setOldFix(null);
          }}
          onRestore={() => {
            onFix({ ...oldFix.request, restore: true });
            setOldFix(null);
          }}
          onCancel={() => setOldFix(null)}
        />
      ) : null}

      <div
        className="pc-body"
        role="tabpanel"
        aria-label={visibleTabs.find((t) => t.id === tab)?.label ?? "View"}
      >
        {!current ? (
          <p className="pc-empty">This Prism has no saved versions yet.</p>
        ) : (
          <div className={cx("pc-stage-wrap", motion && "pc-stage-wrap--motion")}>
            <div className="pc-stage-main">
              {previewMounted ? (
                <div
                  ref={previewHost}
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
                    body={graphic}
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
                    motionReview={motion ? review : undefined}
                    motionIdentity={current?.motionIdentity}
                    contentSha256={current?.contentSha256}
                    identityRefresh={identityRefresh}
                    active={previewActive}
                    savedEngineFingerprint={current ? identity.savedEngineFingerprint(current) : null}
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
                motion ? (
                  <MotionSavedCompare
                    api={api}
                    prismId={prism.id}
                    title={prism.title}
                    versions={versions}
                    selectedVersion={version}
                    onLeave={leaveSavedCompare}
                    identityOf={identity.identityOf}
                  />
                ) : (
                  <DiffView
                    before={prev?.bodyContent ?? null}
                    after={body}
                    fromLabel={prev ? `v${prev.version}` : ""}
                    toLabel={`v${version}`}
                  />
                )
              ) : null}
            </div>
            {commentsOpen ? (
              <PrismCommentDrawer
                comments={cmt.comments}
                version={version}
                canResolve={cmt.canResolve}
                canFixWithAi={Boolean(onFix) && !motion}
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
                needsReview={unplaced}
                onAskAiFix={askAiFixComments}
                onClose={() => {
                  setCommentsOpen(false);
                  setCommentMode(false);
                }}
                motion={
                  motion
                    ? {
                        counts: filterCounts(review.views),
                        render: (filter) => (
                          <MotionReviewPanel review={review} filter={filter} title={displayTitle} />
                        ),
                      }
                    : undefined
                }
              />
            ) : null}
          </div>
        )}
      </div>
    </section>
  );
}
