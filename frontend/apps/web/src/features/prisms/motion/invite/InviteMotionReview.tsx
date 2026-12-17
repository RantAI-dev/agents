import { ApiRequestError, type InviteMotionDto, type RantaiApi } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import { useCallback, useEffect, useMemo, useState } from "react";
import { CanvasGlyph } from "../../canvasGlyphs";
import "../../prismComments.css";
import "../motionPlayer.css";
import { MotionPreview } from "../MotionPreview";
import { MotionReviewPanel } from "../MotionReviewPanel";
import { useMotionEngine } from "../engine";
import {
  engineIdentityKey,
  identityContextKey,
  identityScopeKey,
  useIdentityRefresh,
} from "../identityRefresh";
import { type ThreadFilter, filterCounts } from "../reviewModel";
import { PAUSED_COPY } from "../switches";
import { type MotionReview, useMotionReview } from "../useMotionReview";
import { savedEngineFingerprintFor } from "../versionIdentity";
import "./inviteReview.css";
import {
  inviteDraftScope,
  inviteMedia,
  inviteReviewApi,
  inviteVersion,
  useInviteComments,
} from "./inviteReview";

export type InviteLoad =
  | { kind: "loading" }
  | { kind: "missing" }
  | { kind: "failed" }
  | { kind: "ready"; invite: InviteMotionDto };

/** A personal Motion invite opened from its link: one version, its threads and a composer. */
export function InviteMotionReview({ api, token }: { api: RantaiApi; token: string | null }) {
  const [load, setLoad] = useState<InviteLoad>(token ? { kind: "loading" } : { kind: "missing" });
  const fetchInvite = useCallback(async () => {
    if (!token) return;
    setLoad({ kind: "loading" });
    try {
      setLoad({ kind: "ready", invite: await api.getInviteMotion(token) });
    } catch (err) {
      // 404 covers a wrong, revoked, expired or no-longer-Motion invite alike, by design.
      const gone = err instanceof ApiRequestError && err.status === 404;
      setLoad({ kind: gone ? "missing" : "failed" });
    }
  }, [api, token]);
  useEffect(() => {
    void fetchInvite();
  }, [fetchInvite]);

  if (load.kind === "ready" && token) {
    return <InviteReady api={api} token={token} invite={load.invite} />;
  }
  return <InviteStateView load={load} onRetry={() => void fetchInvite()} />;
}

/** Everything but a loaded invite: what happened and the one thing the reviewer can do. */
export function InviteStateView({ load, onRetry }: { load: InviteLoad; onRetry: () => void }) {
  return (
    <main className="ir ir--state">
      {load.kind === "loading" ? (
        <output className="mp-state" aria-label="Loading the invite">
          <span className="mp-state__frame mp-state__frame--building" aria-hidden="true">
            <CanvasGlyph name="film" size={22} />
          </span>
          <span className="mp-state__title">Opening the film…</span>
        </output>
      ) : load.kind === "failed" ? (
        <div className="mp-state" role="alert">
          <span className="mp-state__title">The film didn't load</span>
          <span className="mp-state__body">Check your connection, then try again.</span>
          <Button size="sm" onClick={onRetry}>
            Try again
          </Button>
        </div>
      ) : (
        <div className="mp-state">
          <h1 className="mp-state__title">This invite isn't available</h1>
          <span className="mp-state__body">
            The link may be mistyped, or the invite was removed or has expired. Ask the person who
            sent it for a new one.
          </span>
        </div>
      )}
    </main>
  );
}

const noop = () => undefined;

function InviteReady({
  api,
  token,
  invite,
}: { api: RantaiApi; token: string; invite: InviteMotionDto }) {
  const [notice, setNotice] = useState<string | null>(null);
  const [filter, setFilter] = useState<ThreadFilter>("open");
  const [shown, setShown] = useState(invite);
  useEffect(() => {
    setShown(invite);
  }, [invite]);
  const engine = useMotionEngine();
  const identityRefresh = useIdentityRefresh({
    identity: shown.motionIdentity,
    key: identityContextKey([
      identityScopeKey(api),
      token,
      shown.version,
      shown.motionIdentity?.sourceSha256,
      engineIdentityKey(engine),
    ]),
    load: async () => {
      const next = await api.getInviteMotion(token);
      return next.version === shown.version ? next.motionIdentity : null;
    },
    accept: (identity) =>
      identity.version === shown.version &&
      identity.sourceSha256 === shown.motionIdentity?.sourceSha256,
    onLoaded: (identity) =>
      setShown((prev) =>
        prev.version === identity.version ? { ...prev, motionIdentity: identity } : prev,
      ),
  });
  const guestApi = useMemo(() => inviteReviewApi(api, token), [api, token]);
  const versions = useMemo(() => [inviteVersion(shown)], [shown]);
  const media = useMemo(
    () => inviteMedia(api, token, shown.version),
    [api, token, shown.version],
  );
  const cmt = useInviteComments(api, token, setNotice);
  const review = useMotionReview({
    enabled: true,
    api: guestApi,
    prismId: inviteDraftScope(token),
    version: shown.version,
    versions,
    cmt,
    onSelectVersion: noop,
    announce: setNotice,
    reveal: noop,
    showLatest: noop,
    saved: noop,
  });
  useEffect(() => {
    if (!notice) return;
    const t = setTimeout(() => setNotice(null), 3200);
    return () => clearTimeout(t);
  }, [notice]);
  return (
    <InviteReviewLayout
      invite={shown}
      review={review}
      media={media}
      identityRefresh={identityRefresh}
      savedEngineFingerprint={savedEngineFingerprintFor(inviteVersion(shown))}
      filter={filter}
      onFilter={setFilter}
      notice={notice}
      commentsFailed={cmt.failed}
      onReloadComments={() => void cmt.reload()}
    />
  );
}

export interface InviteReviewLayoutProps {
  invite: InviteMotionDto;
  review: MotionReview;
  media?: Parameters<typeof MotionPreview>[0]["media"];
  identityRefresh?: Parameters<typeof MotionPreview>[0]["identityRefresh"];
  /** Saved-build proof fingerprint after version-identity integration. */
  savedEngineFingerprint?: string | null | undefined;
  filter: ThreadFilter;
  onFilter: (filter: ThreadFilter) => void;
  notice: string | null;
  commentsFailed: boolean;
  onReloadComments: () => void;
}

const FILTERS: readonly { value: ThreadFilter; label: string }[] = [
  { value: "open", label: "Open" },
  { value: "resolved", label: "Resolved" },
  { value: "all", label: "All" },
];

export function InviteReviewLayout(p: InviteReviewLayoutProps) {
  const title = p.invite.title.trim() || "Untitled film";
  const counts = filterCounts(p.review.views);
  return (
    <main className="ir">
      <header className="ir-head">
        <div className="ir-head__text">
          <h1 className="ir-head__title">{title}</h1>
          <p className="ir-head__meta">
            Version {p.invite.version} · Invited as {p.invite.invitedEmail}
          </p>
        </div>
        <p className="ir-head__hint">
          {p.review.switches.review
            ? "Pause on a frame and press C to comment."
            : PAUSED_COPY.review}
        </p>
      </header>
      <div className="ir-body">
        <section className="ir-stage" aria-label="Film">
          <MotionPreview
            body={p.invite.body}
            title={title}
            prismId={p.review.prismId}
            version={p.invite.version}
            media={p.media}
            savedEngineFingerprint={p.savedEngineFingerprint}
            review={p.review}
            motionIdentity={p.invite.motionIdentity}
            contentSha256={p.invite.motionIdentity.sourceSha256}
            identityRefresh={p.identityRefresh}
          />
        </section>
        <aside className="ir-side" aria-label="Review">
          <fieldset className="pc-cmt__filters">
            <legend className="sr-only">Filter comments</legend>
            {FILTERS.map((f) => (
              <button
                key={f.value}
                type="button"
                className="pc-cmt__tab"
                aria-pressed={p.filter === f.value}
                onClick={() => p.onFilter(f.value)}
              >
                {f.label} ({counts[f.value]})
              </button>
            ))}
          </fieldset>
          {p.commentsFailed ? (
            <div className="ir-side__note" role="alert">
              <span>Comments didn't load.</span>
              <Button size="sm" variant="ghost" onClick={p.onReloadComments}>
                Try again
              </Button>
            </div>
          ) : null}
          <MotionReviewPanel review={p.review} filter={p.filter} title={title} guest />
        </aside>
      </div>
      <output className="ir-notice" aria-live="polite">
        {p.notice ?? ""}
      </output>
    </main>
  );
}
