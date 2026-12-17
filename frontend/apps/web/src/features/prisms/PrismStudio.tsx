import type { PrismDetailDto, RantaiApi } from "@rantai/api-client";
import { Badge, Button, Icon, Modal, cx } from "@rantai/ui";
import { useCallback, useEffect, useState } from "react";
import { type Resource, failureCopy, settle } from "../../lib/resource";
import "./prismStudio.css";
import { normalizeLanguage } from "../workspace/artifacts";
import { AskPane } from "./AskPane";
import { type CanvasTab, PrismCanvas } from "./PrismCanvas";
import { SourcePane } from "./SourcePane";
import { useMotionEngine } from "./motion/engine";
import {
  engineIdentityKey,
  identityContextKey,
  identityScopeKey,
  useIdentityRefresh,
} from "./motion/identityRefresh";
import { asPrismKind, latestVersion } from "./prismModel";
import type { FixRequest } from "./prismRuntime";
import { HUMAN_KIND_LABELS } from "./prismTemplates";
import { askAgentToEdit } from "./quickEdit";

type StudioTab = "ask" | "source";

export interface PrismStudioProps {
  api: RantaiApi;
  prismId: string;
  onBack: () => void;
  onDeleted: () => void;
  /** Preloaded detail (tests); otherwise fetched on mount. */
  initialDetail?: PrismDetailDto;
  initialTab?: StudioTab;
  initialCanvasTab?: CanvasTab;
}

export function PrismStudio({
  api,
  prismId,
  onBack,
  onDeleted,
  initialDetail,
  initialTab = "ask",
  initialCanvasTab,
}: PrismStudioProps) {
  const [detail, setDetail] = useState<Resource<PrismDetailDto>>(
    initialDetail ? { kind: "ready", data: initialDetail } : { kind: "loading" },
  );
  const [selected, setSelected] = useState<number | null>(null);
  const [tab, setTab] = useState<StudioTab>(initialTab);
  const [confirming, setConfirming] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  /** The old version the person chose to start over from; a new one drops what came after it. */
  const [restoring, setRestoring] = useState<number | null>(null);
  // A film under review needs the width (spec §4): on narrow screens the studio column folds to a
  // rail while the review drawer is open, unless the person opens it again.
  const [reviewing, setReviewing] = useState(false);
  const [studioShown, setStudioShown] = useState(false);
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
  const onReviewOpenChange = useCallback((open: boolean) => {
    setReviewing(open);
    if (!open) setStudioShown(false);
  }, []);

  const load = useCallback(
    () => void settle(() => api.getPrism(prismId)).then(setDetail),
    [api, prismId],
  );
  useEffect(() => {
    if (!initialDetail) load();
  }, [load, initialDetail]);

  if (detail.kind !== "ready") {
    return (
      <section className="pz-studio" aria-label="Prism">
        <header className="pz-topbar">
          <Button
            variant="ghost"
            size="sm"
            icon={<Icon name="chevron-left" size={15} />}
            onClick={onBack}
          >
            Prisms
          </Button>
        </header>
        <p className="pz-note" role={detail.kind === "error" ? "alert" : "status"}>
          {detail.kind === "error" ? failureCopy(detail.reason) : "Loading…"}
        </p>
      </section>
    );
  }

  const { prism, versions } = detail.data;
  const kind = asPrismKind(prism.kind);
  const latest = latestVersion(detail.data);
  const current = versions.find((v) => v.version === selected) ?? latest;
  const body = current?.bodyContent ?? "";
  const behind = current && latest && current.version < latest.version ? current.version : null;
  const nextVersion = Math.max(prism.latestVersion, latest?.version ?? 0) + 1;

  const run = <T,>(work: Promise<T>, done: (v: T) => void, failure: string) =>
    work.then(done).catch(() => setNotice(failure));

  const onSaved = (version = nextVersion) => {
    setSelected(null);
    setRestoring(null);
    setNotice(`Saved v${version}.`);
    load();
  };

  /** "Fix with AI" here is a Quick Edit with diagnostics or review comments as the instruction. */
  const fixWithAi = (req: FixRequest) => {
    if (latest && req.version < latest.version && restoring !== req.version) {
      setNotice(`Open v${latest.version} to fix it there.`);
      return;
    }
    setNotice(
      req.mode === "comments"
        ? `Applying comments to v${req.version} with AI…`
        : `Fixing v${req.version} with AI…`,
    );
    const instruction =
      req.mode === "comments"
        ? `${req.error}\n\nAddress every review comment above while preserving all working functionality and design quality.`
        : `Fix this error and change nothing else:\n${req.error}`;
    const targetVersion = versions.find((v) => v.version === req.version) ?? current;
    const targetBody = targetVersion?.bodyContent ?? body;
    const targetLanguage =
      kind === "code" ? normalizeLanguage(targetVersion?.language ?? undefined) : undefined;
    void askAgentToEdit(
      api,
      prism,
      kind,
      targetBody,
      instruction,
      undefined,
      nextVersion - 1,
      targetVersion?.model,
      targetLanguage,
      targetVersion?.entryFile,
    ).then((r) => {
      if (r.kind === "saved") onSaved(r.version.version);
      else setNotice(r.kind === "unchanged" ? "The agent found nothing to change." : r.message);
    });
  };

  return (
    <section className="pz-studio" aria-label={prism.title}>
      <header className="pz-topbar">
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label="Back to Prisms"
          icon={<Icon name="chevron-left" size={16} />}
          onClick={onBack}
        />
        <span className="pz-topbar__title">{prism.title}</span>
        <Badge tone="neutral">{HUMAN_KIND_LABELS[kind]}</Badge>
        <span className="pz-spacer" />
        {notice ? <output className="pz-notice">{notice}</output> : null}
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label="Delete Prism"
          icon={<Icon name="x" size={15} />}
          onClick={() => setConfirming(true)}
        />
      </header>

      <div
        className={cx(
          "pz-split",
          reviewing && "pz-split--reviewing",
          reviewing && !studioShown && "pz-split--folded",
        )}
      >
        <div className="pz-left" id="pz-studio-column">
          {reviewing && !studioShown ? (
            <div className="pz-rail">
              <Button
                variant="ghost"
                size="sm"
                iconOnly
                aria-label="Show Ask agent"
                title="Show Ask agent"
                aria-controls="pz-studio-column"
                aria-expanded={false}
                icon={<Icon name="sparkle" size={15} />}
                onClick={() => setStudioShown(true)}
              />
            </div>
          ) : null}
          <div className="pz-tabs" role="tablist" aria-label="Studio">
            {(["ask", "source"] as const).map((t) => (
              <button
                key={t}
                type="button"
                role="tab"
                aria-selected={tab === t}
                className="pz-tab"
                onClick={() => setTab(t)}
              >
                {t === "ask" ? "Ask agent" : "Source & Patch"}
              </button>
            ))}
          </div>
          {reviewing && studioShown ? (
            <Button
              className="pz-fold"
              variant="ghost"
              size="sm"
              iconOnly
              aria-label="Hide Ask agent"
              title="Hide Ask agent"
              aria-controls="pz-studio-column"
              aria-expanded
              icon={<Icon name="chevron-left" size={15} />}
              onClick={() => setStudioShown(false)}
            />
          ) : null}
          <div className="pz-work" role="tabpanel">
            {behind !== null && restoring !== behind ? (
              <div className="pz-behind">
                <p className="pz-note">
                  You're viewing v{behind}. An edit from here leaves out every change made after it.
                </p>
                <div className="pz-form__actions">
                  <Button size="sm" variant="ghost" onClick={() => setRestoring(behind)}>
                    Edit from v{behind}
                  </Button>
                  <Button size="sm" variant="primary" onClick={() => setSelected(null)}>
                    Go to v{latest?.version}
                  </Button>
                </div>
              </div>
            ) : tab === "ask" ? (
              <AskPane
                key={current?.id ?? "none"}
                api={api}
                prism={prism}
                kind={kind}
                body={body}
                nextVersion={nextVersion}
                model={current?.model}
                language={
                  kind === "code" ? normalizeLanguage(current?.language ?? undefined) : undefined
                }
                entryFile={current?.entryFile}
                onSaved={onSaved}
              />
            ) : (
              <SourcePane
                key={current?.id ?? "none"}
                api={api}
                prismId={prism.id}
                kind={kind}
                body={body}
                nextVersion={nextVersion}
                onSaved={() => onSaved()}
                onReload={load}
              />
            )}
          </div>
        </div>
        <div className="pz-right" aria-label="Preview">
          <PrismCanvas
            api={api}
            detail={detail.data}
            selected={current?.version ?? null}
            onSelect={setSelected}
            mode="studio"
            onFix={fixWithAi}
            onReviewOpenChange={onReviewOpenChange}
            onVersionsChanged={(v) => {
              load();
              setSelected(v);
            }}
            identityRefresh={identityRefresh}
            {...(initialCanvasTab ? { initialTab: initialCanvasTab } : {})}
          />
        </div>
      </div>

      <Modal open={confirming} onClose={() => setConfirming(false)} title="Delete Prism?">
        <p className="pz-note">
          <b>{prism.title}</b> and all its versions and links will be removed.
        </p>
        <div className="pz-form__actions">
          <Button onClick={() => setConfirming(false)}>Cancel</Button>
          <Button
            variant="danger"
            onClick={() =>
              run(api.deletePrism(prism.id), onDeleted, "Couldn't delete the Prism.").finally(() =>
                setConfirming(false),
              )
            }
          >
            Delete
          </Button>
        </div>
      </Modal>
    </section>
  );
}
