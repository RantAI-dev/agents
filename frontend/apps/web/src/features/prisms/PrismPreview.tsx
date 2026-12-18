import type {
  CodeLanguage,
  MotionVersionIdentityDto,
  PrismKind,
  RantaiApi,
} from "@rantai/api-client";
import { Badge, Button, Icon, cx } from "@rantai/ui";
import { useEffect, useMemo, useReducer, useRef, useState } from "react";
import { MarkdownBody } from "../workspace/MarkdownBody";
import { CodeRunner } from "./CodeRunner";
import { DeckPlayer } from "./DeckPlayer";
import { CodeView } from "./SourceViews";
import { SvgViewer } from "./SvgViewer";
import { CanvasGlyph } from "./canvasGlyphs";
import { MotionPreview } from "./motion/MotionPreview";
import type { IdentityRefreshControl } from "./motion/identityRefresh";
import { motionMedia } from "./motion/media";
import type { MotionReview } from "./motion/useMotionReview";
import type { PendingAnchor, PreviewPin } from "./prismComments";
import {
  type BridgeMessage,
  type ConsoleState,
  EMPTY_CONSOLE,
  type ViewportId,
  consoleReducer,
  forgetRenderedHtml,
  loadRenderedPage,
  parseBridgeMessage,
  peekRenderedHtml,
  viewportWidth,
} from "./prismRuntime";
import "./prismRenderers.css";

export interface PrismPreviewProps {
  kind: PrismKind;
  title: string;
  body: string;
  /** Live renderers need the Prism and its exact version; without them the source shows. */
  api?: RantaiApi | undefined;
  prismId?: string | undefined;
  version?: number | undefined;
  language?: CodeLanguage | undefined;
  viewport?: ViewportId | undefined;
  /** Sends diagnostics back to the agent; the button is hidden without it. */
  onFix?: ((error: string) => void) | undefined;
  /** The rendered Mermaid SVG, captured from the bridge for SVG/PNG export. */
  onSvg?: ((svg: string) => void) | undefined;
  fileUrl?: ((contentUrl: string) => string) | undefined;
  /** Visual comment pin mode (element picker in iframe) + floating open comment pins. */
  commentMode?: boolean | undefined;
  pins?: readonly PreviewPin[] | undefined;
  activeCommentId?: string | null | undefined;
  onPickAnchor?: ((anchor: PendingAnchor) => void) | undefined;
  onSelectPin?: ((commentId: string) => void) | undefined;
  onCancelPick?: (() => void) | undefined;
  onErrorsChange?: ((errors: readonly string[]) => void) | undefined;
  /** Motion review: pins, markers and click-to-pin on the player. */
  motionReview?: MotionReview | undefined;
  /** Saved-build identity for a Motion version. */
  motionIdentity?: MotionVersionIdentityDto | null | undefined;
  /** Immutable source digest of this exact saved version. */
  contentSha256?: string | undefined;
  /** Bounded identity refresh state for a pending/rendering Motion version. */
  identityRefresh?: IdentityRefreshControl | undefined;
  /** False while the preview host sits in a hidden tab: no proof or acceptance may arm. */
  active?: boolean | undefined;
  /** Saved-build proof fingerprint for confirmed stills when the running engine differs. */
  savedEngineFingerprint?: string | null | undefined;
}

/** One live renderer per kind; every untrusted document runs in a script-only sandbox. */
export function PrismPreview(props: PrismPreviewProps) {
  const { kind, title, body, api, prismId, version, viewport = "desktop" } = props;
  const live = api && prismId && version !== undefined;
  // One media object per exact saved version, so equivalent parent renders keep the same proof slot.
  const media = useMemo(
    () => (kind === "motion" && live ? motionMedia(api, prismId, version) : undefined),
    [kind, live, api, prismId, version],
  );
  // A saved Markdown document previews the server render so handles and print share one output.
  if (kind === "markdown" && !live) return <MarkdownView body={body} />;
  if (kind === "svg") return <SvgViewer svg={body} title={title} width={viewportWidth(viewport)} />;
  if (kind === "deck") {
    return (
      <DeckPlayer
        key={version}
        body={body}
        title={title}
        api={api}
        {...(live ? { prismId, version } : {})}
      />
    );
  }
  if (kind === "motion") {
    return (
      <MotionPreview
        body={body}
        title={title}
        prismId={prismId}
        version={version}
        media={media}
        review={props.motionReview}
        motionIdentity={props.motionIdentity}
        contentSha256={props.contentSha256}
        identityRefresh={props.identityRefresh}
        active={props.active}
        savedEngineFingerprint={props.savedEngineFingerprint}
      />
    );
  }
  if (!live) {
    return <CodeView body={body} label={`${title} source`} />;
  }
  if (kind === "code") {
    return (
      <CodeRunner
        key={version}
        api={api}
        prismId={prismId}
        version={version}
        body={body}
        initialLanguage={props.language ?? "python"}
        fileUrl={props.fileUrl ?? ((u) => api.fileContentUrl(u))}
        onFix={props.onFix}
      />
    );
  }
  return (
    <FramePreview
      api={api}
      prismId={prismId}
      version={version}
      kind={kind}
      title={title}
      width={kind === "mermaid" || kind === "markdown" ? null : viewportWidth(viewport)}
      onFix={props.onFix}
      onSvg={props.onSvg}
      commentMode={props.commentMode}
      pins={props.pins}
      activeCommentId={props.activeCommentId}
      onPickAnchor={props.onPickAnchor}
      onSelectPin={props.onSelectPin}
      onCancelPick={props.onCancelPick}
      onErrorsChange={props.onErrorsChange}
    />
  );
}

interface FramePreviewProps {
  api: RantaiApi;
  prismId: string;
  version: number;
  kind: PrismKind;
  title: string;
  width: number | null;
  onFix?: ((error: string) => void) | undefined;
  onSvg?: ((svg: string) => void) | undefined;
  commentMode?: boolean | undefined;
  pins?: readonly PreviewPin[] | undefined;
  activeCommentId?: string | null | undefined;
  onPickAnchor?: ((anchor: PendingAnchor) => void) | undefined;
  onSelectPin?: ((commentId: string) => void) | undefined;
  onCancelPick?: (() => void) | undefined;
  onErrorsChange?: ((errors: readonly string[]) => void) | undefined;
  /** Preloaded compiled HTML (tests); otherwise fetched and cached per version. */
  initialHtml?: string;
}

export interface LoadedDoc {
  prismId: string;
  version: number;
  buildGen: number;
  html: string;
  built: boolean;
}

export interface FetchGenTracker {
  prismId: string;
  version: number;
  reloadToken: number;
  buildGen: number;
}

/** Assigns a fresh `buildGen` on every target/version switch or forced reload. */
export function nextFetchGen(
  prev: FetchGenTracker,
  prismId: string,
  version: number,
  reloadToken: number,
): FetchGenTracker {
  if (prev.prismId === prismId && prev.version === version && prev.reloadToken === reloadToken) {
    return prev;
  }
  return { prismId, version, reloadToken, buildGen: prev.buildGen + 1 };
}

/** Resolves the active document for `target`, never reusing a stale or failed prior generation. */
export function resolveCurrentDoc(
  loadedDoc: LoadedDoc | null,
  syncHtml: string | null,
  target: { prismId: string; version: number; buildGen: number },
): LoadedDoc | null {
  if (
    loadedDoc &&
    loadedDoc.prismId === target.prismId &&
    loadedDoc.version === target.version &&
    loadedDoc.buildGen === target.buildGen
  ) {
    return loadedDoc;
  }
  if (syncHtml !== null) {
    return { ...target, html: syncHtml, built: true };
  }
  return null;
}

export interface FrameIdentity {
  prismId: string;
  version: number;
  buildGen?: number | undefined;
}

/** Never promotes a failed/diagnostic build into `lastGood`, so Reload doesn't remount old errors. */
export function nextLastGood<T>(prev: T | null, next: T, built: boolean): T | null {
  return built ? next : prev;
}

interface ScopedConsole {
  key: string;
  state: ConsoleState;
}

function scopedConsoleReducer(
  current: ScopedConsole,
  action: { key: string; msg: BridgeMessage | "reset" },
): ScopedConsole {
  if (action.msg === "reset") return { key: action.key, state: EMPTY_CONSOLE };
  const base = current.key === action.key ? current.state : EMPTY_CONSOLE;
  return { key: action.key, state: consoleReducer(base, action.msg) };
}

/** A bridge message is accepted only when the mounted iframe holds the exact active `(prismId, version, buildGen)`. */
export function acceptFrameMessage(frameDoc: FrameIdentity | null, target: FrameIdentity): boolean {
  return (
    frameDoc !== null &&
    frameDoc.prismId === target.prismId &&
    frameDoc.version === target.version &&
    (frameDoc.buildGen ?? 0) === (target.buildGen ?? 0)
  );
}

/** React, HTML and Mermaid: the server-compiled, zero-egress bundle in a sandboxed iframe. */
export function FramePreview({
  api,
  prismId,
  version,
  kind,
  title,
  width,
  onFix,
  onSvg,
  commentMode = false,
  pins = [],
  activeCommentId = null,
  onPickAnchor,
  onSelectPin,
  onCancelPick,
  onErrorsChange,
  initialHtml,
}: FramePreviewProps) {
  const [reloadToken, setReloadToken] = useState(0);
  const genTrackerRef = useRef<FetchGenTracker>({
    prismId,
    version,
    reloadToken,
    buildGen: 0,
  });
  genTrackerRef.current = nextFetchGen(genTrackerRef.current, prismId, version, reloadToken);
  const { buildGen } = genTrackerRef.current;
  const docKey = `${prismId}:${version}:${buildGen}`;
  const syncHtml = initialHtml ?? peekRenderedHtml(prismId, version);
  const [loadedDoc, setLoadedDoc] = useState<LoadedDoc | null>(() =>
    syncHtml !== null ? { prismId, version, buildGen: 0, html: syncHtml, built: true } : null,
  );
  const [lastGood, setLastGood] = useState<LoadedDoc | null>(() =>
    syncHtml !== null ? { prismId, version, buildGen: 0, html: syncHtml, built: true } : null,
  );
  const [failedKey, setFailedKey] = useState<string | null>(null);
  const [reloads, setReloads] = useState(0);
  const [scopedLog, dispatchLog] = useReducer(scopedConsoleReducer, {
    key: docKey,
    state: EMPTY_CONSOLE,
  });
  const frame = useRef<HTMLIFrameElement>(null);
  const onSvgRef = useRef(onSvg);
  onSvgRef.current = onSvg;
  const onPickRef = useRef(onPickAnchor);
  onPickRef.current = onPickAnchor;
  const commentModeRef = useRef(commentMode);
  /** Exact `(prismId, version, buildGen)` currently rendered in the mounted iframe, or null when empty. */
  const frameDocRef = useRef<FrameIdentity | null>(null);
  const targetDocRef = useRef<FrameIdentity>({ prismId, version, buildGen });
  targetDocRef.current = { prismId, version, buildGen };
  commentModeRef.current = commentMode;

  const currentDoc: LoadedDoc | null = resolveCurrentDoc(loadedDoc, syncHtml, {
    prismId,
    version,
    buildGen,
  });
  const fallbackDoc: LoadedDoc | null = lastGood && lastGood.prismId === prismId ? lastGood : null;
  const displayedDoc: LoadedDoc | null = currentDoc ?? fallbackDoc;
  const failed = failedKey === docKey && currentDoc === null;
  const loading = currentDoc === null && !failed;
  const updatingOverLastGood = loading && fallbackDoc !== null;
  const visibleLog = scopedLog.key === docKey ? scopedLog.state : EMPTY_CONSOLE;
  // Mount a fresh iframe whenever the rendered document transitions from empty or changes version/gen
  // so Chromium never races mutating `srcDoc=""` -> full HTML on an in-flight `about:srcdoc` frame.
  const frameKey = `${reloads}:${displayedDoc ? `${displayedDoc.prismId}:${displayedDoc.version}:${displayedDoc.buildGen}` : "empty"}`;
  frameDocRef.current = displayedDoc
    ? {
        prismId: displayedDoc.prismId,
        version: displayedDoc.version,
        buildGen: displayedDoc.buildGen,
      }
    : null;

  useEffect(() => {
    onErrorsChange?.(visibleLog.errors);
  }, [visibleLog.errors, onErrorsChange]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: re-sync comment mode when the target document settles.
  useEffect(() => {
    if (!acceptFrameMessage(frameDocRef.current, targetDocRef.current)) return;
    frame.current?.contentWindow?.postMessage(
      { source: "rantai-prism-host", type: "comment-mode", enabled: commentMode },
      "*",
    );
  }, [commentMode, docKey, displayedDoc?.version, displayedDoc?.buildGen]);

  useEffect(() => {
    if (initialHtml !== undefined) return;
    dispatchLog({ key: docKey, msg: "reset" });
    const syncHit = peekRenderedHtml(prismId, version);
    if (syncHit !== null) {
      const next: LoadedDoc = { prismId, version, buildGen, html: syncHit, built: true };
      setLoadedDoc(next);
      setLastGood(next);
      setFailedKey((k) => (k === docKey ? null : k));
      return;
    }
    let active = true;
    setFailedKey((k) => (k === docKey ? null : k));
    loadRenderedPage(api, prismId, version).then(
      (page) => {
        if (!active) return;
        const next: LoadedDoc = {
          prismId,
          version,
          buildGen,
          html: page.html,
          built: page.built,
        };
        setLoadedDoc(next);
        setLastGood((prev) => nextLastGood(prev, next, page.built));
      },
      () => active && setFailedKey(docKey),
    );
    return () => {
      active = false;
    };
  }, [api, prismId, version, buildGen, docKey, initialHtml]);

  useEffect(() => {
    const onMessage = (event: MessageEvent) => {
      // Only our own frame: a sandboxed document posts from an opaque origin, so match the window.
      if (!frame.current || event.source !== frame.current.contentWindow) return;
      // The last good page of another version or superseded build stays on screen while this one
      // loads; what it reports (errors, picks) is not about this build.
      if (!acceptFrameMessage(frameDocRef.current, targetDocRef.current)) return;
      const msg = parseBridgeMessage(event.data);
      if (!msg) return;
      const { prismId: pId, version: ver, buildGen: gen = 0 } = targetDocRef.current;
      dispatchLog({ key: `${pId}:${ver}:${gen}`, msg });
      if (msg.type === "svg") onSvgRef.current?.(msg.svg);
      if (msg.type === "ready" && commentModeRef.current) {
        frame.current.contentWindow?.postMessage(
          { source: "rantai-prism-host", type: "comment-mode", enabled: true },
          "*",
        );
      }
      if (msg.type === "pick") {
        onPickRef.current?.({
          kind: "element",
          anchor: {
            xPct: msg.xPct,
            yPct: msg.yPct,
            selector: msg.selector,
            tagName: msg.tagName,
            quotedText: msg.quotedText,
            openTag: msg.openTag,
            nth: msg.nth,
            of: msg.of,
          },
        });
      }
    };
    window.addEventListener("message", onMessage);
    return () => window.removeEventListener("message", onMessage);
  }, []);

  const reload = () => {
    // A page that reported errors or failed to build may be a diagnostic that a new build replaces.
    const shouldRefetch = failed || visibleLog.errors.length > 0 || currentDoc?.built === false;
    const nextGen = shouldRefetch ? buildGen + 1 : buildGen;
    if (shouldRefetch) {
      forgetRenderedHtml(prismId, version);
      setLoadedDoc((d) => (d && d.prismId === prismId && d.version === version ? null : d));
      setReloadToken((n) => n + 1);
    }
    dispatchLog({ key: `${prismId}:${version}:${nextGen}`, msg: "reset" });
    setReloads((n) => n + 1);
  };
  return (
    <div className="pc-live">
      <div className={cx("pc-stage", width !== null && "pc-stage--device")}>
        <div
          className="pc-device"
          style={width !== null ? { width: `${width}px` } : undefined}
          data-width={width ?? "full"}
        >
          <iframe
            key={frameKey}
            ref={frame}
            className="pc-frame"
            title={`${title} preview`}
            sandbox="allow-scripts"
            referrerPolicy="no-referrer"
            srcDoc={displayedDoc?.html ?? ""}
          />
          {commentMode ? (
            <div className="pc-pick-banner">
              <span className="pc-pick-banner__dot" aria-hidden="true" />
              <span>Click any element to pin a comment</span>
              {onCancelPick ? (
                <button type="button" className="pc-pick-banner__cancel" onClick={onCancelPick}>
                  Cancel
                </button>
              ) : null}
            </div>
          ) : null}
          {pins.length > 0 && !commentMode ? (
            <div className="pc-pins">
              {pins.map((pin) => (
                <button
                  key={pin.commentId}
                  type="button"
                  className={cx("pc-pin", activeCommentId === pin.commentId && "pc-pin--active")}
                  style={{ left: `${pin.xPct}%`, top: `${pin.yPct}%` }}
                  aria-label={`Comment ${pin.index} by ${pin.author}: ${pin.body.slice(0, 80)}`}
                  title={`${pin.author}: ${pin.body.slice(0, 120)}`}
                  onClick={() => onSelectPin?.(pin.commentId)}
                >
                  {pin.index}
                </button>
              ))}
            </div>
          ) : null}
          {updatingOverLastGood ? (
            <output className="pc-updating-pill" aria-live="polite">
              Updating preview…
            </output>
          ) : loading ? (
            <output className="pc-skeleton">
              <span className="pc-skeleton__bar" />
              <span className="pc-skeleton__bar pc-skeleton__bar--short" />
              <span className="pc-skeleton__block" />
              <span className="pc-skeleton__label">
                {kind === "react"
                  ? "Compiling React…"
                  : kind === "mermaid"
                    ? "Drawing…"
                    : "Loading…"}
              </span>
            </output>
          ) : null}
          {failed ? (
            <div className="pc-skeleton pc-skeleton--error" role="alert">
              <Icon name="alert" size={18} />
              <span>Couldn't build this preview.</span>
              <Button size="sm" onClick={() => reload()}>
                Retry
              </Button>
            </div>
          ) : null}
        </div>
      </div>
      <ConsoleBar
        state={visibleLog}
        onReload={currentDoc !== null ? () => reload() : undefined}
        onFix={onFix}
      />
    </div>
  );
}

export interface ConsoleBarProps {
  state: ConsoleState;
  onFix?: ((error: string) => void) | undefined;
  onReload?: (() => void) | undefined;
  initialOpen?: boolean;
}

/** Collapsible console fed by the iframe bridge; an error surfaces a one-click fix. */
export function ConsoleBar({ state, onFix, onReload, initialOpen = false }: ConsoleBarProps) {
  const [open, setOpen] = useState(initialOpen);
  const errorCount = state.errors.length;
  useEffect(() => {
    if (errorCount > 0) setOpen(true);
  }, [errorCount]);
  return (
    <section
      className={cx("pc-console", errorCount > 0 && "pc-console--error")}
      aria-label="Console"
    >
      <header className="pc-console__bar">
        <button
          type="button"
          className="pc-console__toggle"
          aria-expanded={open}
          onClick={() => setOpen((v) => !v)}
        >
          <CanvasGlyph name={open ? "chevron-up" : "terminal"} size={13} />
          Console
          <span className="pc-console__count rai-mono">{state.entries.length}</span>
        </button>
        {errorCount > 0 ? (
          <Badge tone="danger" dot>
            {errorCount === 1 ? "1 error" : `${errorCount} errors`}
          </Badge>
        ) : state.ready ? (
          <span className="pc-console__ok">Running</span>
        ) : null}
        <span className="pc-grow" />
        {onReload ? (
          <button type="button" className="pc-console__act" onClick={onReload}>
            Reload
          </button>
        ) : null}
        {errorCount > 0 && onFix ? (
          <Button
            size="sm"
            variant="primary"
            className="pc-fix"
            icon={<Icon name="sparkle" size={13} />}
            onClick={() => onFix(state.errors.join("\n"))}
          >
            Fix with AI
          </Button>
        ) : null}
      </header>
      {open ? (
        <ol className="pc-console__log" aria-live="polite">
          {state.entries.length === 0 ? (
            <li className="pc-console__empty">No output yet.</li>
          ) : (
            state.entries.map((e) => (
              <li key={e.id} className={cx("pc-console__line", `pc-console__line--${e.level}`)}>
                <span className="pc-console__lvl">{e.level}</span>
                <span className="pc-console__msg">{e.message}</span>
              </li>
            ))
          )}
        </ol>
      ) : null}
    </section>
  );
}

/** Rich Markdown through the chat renderer: model text never becomes live HTML. */
export function MarkdownView({ body }: { body: string }) {
  return (
    <div className="pc-doc">
      <MarkdownBody source={body} className="pc-doc__page" />
    </div>
  );
}
