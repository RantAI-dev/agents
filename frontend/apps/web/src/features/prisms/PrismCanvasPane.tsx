import type { PrismDetailDto, RantaiApi } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { useContext, useEffect, useRef, useState } from "react";
import { type Resource, failureCopy, settle } from "../../lib/resource";
import { type ParsedArtifact, artifactSubtitle } from "../workspace/artifacts";
import { PrismCanvas } from "./PrismCanvas";
import { CodeView } from "./SourceViews";
import { CanvasGlyph, KIND_GLYPHS } from "./canvasGlyphs";
import { MotionBuilding } from "./motion/MotionPreview";
import { useMotionEngine } from "./motion/engine";
import {
  engineIdentityKey,
  identityContextKey,
  identityScopeKey,
  useIdentityRefresh,
} from "./motion/identityRefresh";
import { PrismChatContext } from "./prismChat";
import { latestVersion } from "./prismModel";
import type { FixRequest } from "./prismRuntime";

/** What the chat's split pane shows: a saved Prism version, or an artifact still streaming. */
export type CanvasTarget =
  | { type: "prism"; prismId: string; version: number | null }
  /** `unsaved`: its answer broke off, so it can be read but will not become a Prism. */
  | { type: "draft"; artifact: ParsedArtifact; unsaved?: boolean };

export interface PrismCanvasPaneProps {
  api: RantaiApi;
  target: CanvasTarget;
  /** Bumped after a new version is saved so the pane refetches the version list. */
  reloadKey?: number;
  onClose: () => void;
  onExpand?: ((prismId: string) => void) | undefined;
  onFix?: ((req: FixRequest) => void) | undefined;
  onSelectVersion?: ((prismId: string, version: number) => void) | undefined;
  fileUrl?: ((contentUrl: string) => string) | undefined;
  /** Preloaded detail (tests). */
  initialDetail?: PrismDetailDto;
}

/** The right-hand split pane beside a conversation (a full-screen drawer on phones). */
export function PrismCanvasPane(props: PrismCanvasPaneProps) {
  const { target } = props;
  return (
    <aside className="pc-pane" aria-label="Artifact canvas">
      {target.type === "draft" ? (
        <DraftCanvas artifact={target.artifact} unsaved={target.unsaved} onClose={props.onClose} />
      ) : (
        <LiveCanvas {...props} prismId={target.prismId} version={target.version} />
      )}
    </aside>
  );
}

function LiveCanvas({
  api,
  prismId,
  version,
  reloadKey = 0,
  onClose,
  onExpand,
  onFix,
  onSelectVersion,
  fileUrl,
  initialDetail,
}: PrismCanvasPaneProps & { prismId: string; version: number | null }) {
  const chat = useContext(PrismChatContext);
  const [detail, setDetail] = useState<Resource<PrismDetailDto>>(
    initialDetail ? { kind: "ready", data: initialDetail } : { kind: "loading" },
  );
  const [selected, setSelected] = useState<number | null>(version);
  const [refetch, setRefetch] = useState(0);
  const shown = useRef<string | null>(initialDetail?.prism.id ?? null);
  const engine = useMotionEngine();
  const readyDetail = detail.kind === "ready" ? detail.data : null;
  const shownVersion = readyDetail ? (selected ?? latestVersion(readyDetail)?.version ?? 0) : 0;
  const shownRecord = readyDetail?.versions.find((v) => v.version === shownVersion);
  const identityRefresh = useIdentityRefresh({
    identity: shownRecord?.motionIdentity,
    key: identityContextKey([
      identityScopeKey(api),
      prismId,
      shownVersion,
      shownRecord?.contentSha256,
      engineIdentityKey(engine),
    ]),
    load: async () => {
      const next = await api.getPrism(prismId);
      return (
        next.versions.find(
          (v) => v.version === shownVersion && v.contentSha256 === shownRecord?.contentSha256,
        )?.motionIdentity ?? null
      );
    },
    accept: (identity) =>
      identity.version === shownVersion && identity.sourceSha256 === shownRecord?.contentSha256,
    onLoaded: (identity) =>
      setDetail((prev) => {
        if (prev.kind !== "ready" || prev.data.prism.id !== prismId) return prev;
        const versions = prev.data.versions.map((v) =>
          v.version === shownVersion && v.contentSha256 === identity.sourceSha256
            ? { ...v, motionIdentity: identity }
            : v,
        );
        return { ...prev, data: { ...prev.data, versions } };
      }),
  });

  useEffect(() => setSelected(version), [version]);
  useEffect(() => {
    if (initialDetail && reloadKey === 0 && refetch === 0) return;
    let active = true;
    // Switching Prisms shows the skeleton; a refetch of the same one keeps the current view.
    if (shown.current !== prismId) setDetail({ kind: "loading" });
    void settle(() => api.getPrism(prismId)).then((next) => {
      if (!active) return;
      shown.current = prismId;
      setDetail(next);
    });
    return () => {
      active = false;
    };
  }, [api, prismId, reloadKey, refetch, initialDetail]);

  if (detail.kind !== "ready") {
    return (
      <div className="pc pc--pane">
        <header className="pc-bar">
          <span className="pc-bar__title">{detail.kind === "error" ? "Artifact" : "Opening…"}</span>
          <span className="pc-grow" />
          <Button
            size="sm"
            variant="ghost"
            iconOnly
            aria-label="Close canvas"
            icon={<Icon name="x" size={15} />}
            onClick={onClose}
          />
        </header>
        {detail.kind === "error" ? (
          <p className="pc-empty" role="alert">
            {failureCopy(detail.reason)}
          </p>
        ) : (
          <output className="pc-skeleton pc-skeleton--pane">
            <span className="pc-skeleton__bar" />
            <span className="pc-skeleton__bar pc-skeleton__bar--short" />
            <span className="pc-skeleton__block" />
          </output>
        )}
      </div>
    );
  }
  return (
    <PrismCanvas
      key={prismId}
      api={api}
      detail={detail.data}
      selected={selected}
      onSelect={(v) => {
        setSelected(v);
        onSelectVersion?.(prismId, v);
      }}
      mode="pane"
      chat={chat}
      onClose={onClose}
      onExpand={onExpand ? () => onExpand(prismId) : undefined}
      onFix={onFix}
      fileUrl={fileUrl}
      identityRefresh={identityRefresh}
      onVersionsChanged={(v) => {
        setRefetch((n) => n + 1);
        setSelected(v);
        if (v !== null) onSelectVersion?.(prismId, v);
      }}
    />
  );
}

/** The artifact as it streams in, before it is saved as a Prism. */
export function DraftCanvas({
  artifact,
  unsaved = false,
  onClose,
}: {
  artifact: ParsedArtifact;
  unsaved?: boolean | undefined;
  onClose: () => void;
}) {
  const end = useRef<HTMLDivElement>(null);
  const length = artifact.body.length;
  useEffect(() => {
    if (length > 0) end.current?.scrollIntoView?.({ block: "end" });
  }, [length]);
  return (
    <section className="pc pc--pane pc--draft" aria-label={`${artifact.title} canvas`}>
      <header className="pc-bar">
        <div className="pc-bar__id">
          <span className="pc-kind">
            <CanvasGlyph name={KIND_GLYPHS[artifact.kind]} size={14} />
          </span>
          <div className="pc-bar__titles">
            <span className="pc-bar__title">{artifact.title}</span>
            <span className="pc-bar__kind">
              {artifactSubtitle(artifact.kind, artifact.language)}
            </span>
          </div>
          {unsaved ? (
            <span className="pc-bar__kind">Not saved</span>
          ) : (
            <output className="pc-writing">
              <span className="pc-writing__dot" aria-hidden="true" />
              {artifact.streaming ? "Writing…" : "Saving…"}
            </output>
          )}
        </div>
        <span className="pc-grow" />
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          aria-label="Close canvas"
          icon={<Icon name="x" size={15} />}
          onClick={onClose}
        />
      </header>
      <div className="pc-body">
        {artifact.kind === "motion" ? (
          // A scene is never parsed or drawn until its tag has closed and it is saved.
          <MotionBuilding title={artifact.title} />
        ) : (
          <>
            <CodeView body={artifact.body || " "} label={`${artifact.title} source`} />
            <div ref={end} />
          </>
        )}
      </div>
    </section>
  );
}
