import type { PrismGrantDto, PrismKind, RantaiApi } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { type ReactNode, useEffect, useRef, useState } from "react";
import type { MenuItem } from "./CanvasMenus";
import { ShareAccessList } from "./ShareAccessList";
import { copyText } from "./StudioPanels";
import { CanvasGlyph } from "./canvasGlyphs";
import {
  EMPTY_ACCESS,
  type GeneralAccessMode,
  type GrantBody,
  type GrantPrincipalKind,
  type GrantRole,
  type PrismAccessState,
  grantRequest,
  loadPrismAccess,
} from "./prismAccess";
import { type ShareLinks, sharePrism } from "./prismModel";
import { HUMAN_KIND_LABELS, PrismCardCover } from "./prismTemplates";
import "./sharePopover.css";

export const SHARE_TTLS: readonly { label: string; short: string; seconds: number }[] = [
  { label: "1 hour", short: "1h", seconds: 3600 },
  { label: "1 day", short: "1d", seconds: 86_400 },
  { label: "7 days", short: "7d", seconds: 604_800 },
  { label: "30 days", short: "30d", seconds: 2_592_000 },
];

type ShareTab = "share" | "export";

const ACCESS_MODES: readonly {
  id: GeneralAccessMode;
  label: string;
  desc: string;
  icon: "lock" | "users" | "globe";
}[] = [
  {
    id: "restricted",
    label: "Restricted",
    desc: "Only people & groups added above",
    icon: "lock",
  },
  {
    id: "workspace",
    label: "Anyone in workspace",
    desc: "Everyone in your org can view",
    icon: "users",
  },
  {
    id: "public",
    label: "Anyone with the link",
    desc: "Anyone on the internet with the link",
    icon: "globe",
  },
];

export const MOTION_PUBLIC_LINK_REASON =
  "Public links aren't available for Motion yet. Invite people instead.";

export interface SharePopoverProps {
  api: RantaiApi;
  prismId: string;
  /** The version on screen; public links are pinned to it, never to "latest". */
  version: number;
  title?: string;
  kind?: PrismKind;
  exports?: readonly MenuItem[];
  onClose: () => void;
  initialLinks?: ShareLinks;
  initialAccess?: PrismAccessState;
  initialTab?: ShareTab;
  /** Rendered exports made on the server (Motion MP4), above the local downloads. */
  serverExport?: ReactNode;
}

function exportMeta(item: MenuItem): { badge: string; subtitle: string; isPdf?: boolean } {
  switch (item.id) {
    case "html":
      return { badge: "</>", subtitle: "Standalone web page" };
    case "svg":
      return { badge: "SVG", subtitle: "Scalable vector graphic" };
    case "png":
      return { badge: "PNG", subtitle: "High-resolution raster image" };
    case "print":
      return { badge: "PDF", subtitle: "Opens your browser's print dialog", isPdf: true };
    default:
      return {
        badge: (item.hint ?? ".txt").replace(/^\./, "").toUpperCase().slice(0, 4),
        subtitle: item.hint ? `Source file (${item.hint})` : "Plain source file",
      };
  }
}

/** Claude-style Share & Export popover backed by real Prism RBAC grants + public share links. */
export function SharePopover({
  api,
  prismId,
  version,
  title = "Untitled Prism",
  kind = "react",
  exports: exportItems = [],
  onClose,
  initialLinks,
  initialAccess,
  initialTab = "share",
  serverExport,
}: SharePopoverProps) {
  const [tab, setTab] = useState<ShareTab>(initialTab);
  const [ttl, setTtl] = useState<number>(604_800);
  const [showSettings, setShowSettings] = useState(false);
  const [access, setAccess] = useState<PrismAccessState>(initialAccess ?? EMPTY_ACCESS);
  const publicLinkBlocked = kind === "motion";
  const [mode, setMode] = useState<GeneralAccessMode>(
    !publicLinkBlocked && initialLinks ? "public" : "restricted",
  );
  const [modeMenuOpen, setModeMenuOpen] = useState(false);
  const [links, setLinks] = useState<ShareLinks | null>(
    publicLinkBlocked ? null : (initialLinks ?? null),
  );
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const inviteRef = useRef<HTMLInputElement>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    if (initialAccess) return;
    let active = true;
    void loadPrismAccess(api, prismId)
      .then((loaded) => {
        if (!active) return;
        setAccess(loaded);
        if (!initialLinks && loaded.grants.some((g) => g.principalKind === "tenant")) {
          setMode("workspace");
        }
      })
      .catch(() => undefined);
    return () => {
      active = false;
    };
  }, [api, prismId, initialAccess, initialLinks]);

  useEffect(
    () => () => {
      if (timer.current) clearTimeout(timer.current);
    },
    [],
  );

  const flashCopied = () => {
    setCopied(true);
    if (timer.current) clearTimeout(timer.current);
    timer.current = setTimeout(() => setCopied(false), 2000);
  };

  const tenantGrant = access.grants.find((g) => g.principalKind === "tenant") ?? null;

  const upsertGrant = async (body: GrantBody): Promise<PrismGrantDto | null> => {
    setError(null);
    setBusy(true);
    try {
      const saved = await api.upsertPrismGrant(prismId, grantRequest(body, version));
      setAccess((prev) => ({
        ...prev,
        grants: [...prev.grants.filter((g) => g.principalId !== saved.principalId), saved],
      }));
      return saved;
    } catch {
      setError("Enter a valid email address or pick a workspace member/group.");
      return null;
    } finally {
      setBusy(false);
    }
  };

  const removeGrant = async (principalId: string) => {
    setError(null);
    setBusy(true);
    try {
      await api.deletePrismGrant(prismId, principalId);
      setAccess((prev) => ({
        ...prev,
        grants: prev.grants.filter((g) => g.principalId !== principalId),
      }));
    } catch {
      setError("Couldn't remove access.");
    } finally {
      setBusy(false);
    }
  };

  const selectMode = async (next: GeneralAccessMode) => {
    setModeMenuOpen(false);
    setError(null);
    if (next === mode || (next === "public" && publicLinkBlocked)) return;
    if (next === "workspace") {
      if (access.tenantId) {
        const ok = await upsertGrant({
          principalKind: "tenant",
          principalId: access.tenantId,
          accessLevel: "view",
        });
        if (!ok) return;
      }
      setMode("workspace");
      return;
    }
    if (tenantGrant) {
      await removeGrant(tenantGrant.principalId);
    }
    setMode(next);
  };

  const workspacePrismUrl = () => {
    const origin = typeof window !== "undefined" ? window.location.origin : "";
    return `${origin}/prisms/${prismId}`;
  };

  const copyLink = async (forcePublic = false) => {
    setError(null);
    const usePublic = forcePublic || mode === "public";
    if (usePublic && publicLinkBlocked) {
      setMode("restricted");
      return;
    }
    if (!usePublic) {
      await copyText(workspacePrismUrl());
      flashCopied();
      return;
    }
    if (links) {
      await copyText(links.publicUrl);
      flashCopied();
      return;
    }
    setBusy(true);
    try {
      const minted = await sharePrism(api, prismId, version, ttl);
      setLinks(minted);
      setMode("public");
      await copyText(minted.publicUrl);
      flashCopied();
    } catch {
      setError("Couldn't create a public link. Try again.");
    } finally {
      setBusy(false);
    }
  };

  const accessModes = publicLinkBlocked
    ? ACCESS_MODES.filter((m) => m.id !== "public")
    : ACCESS_MODES;
  const activeMode = ACCESS_MODES.find((m) => m.id === mode) ?? ACCESS_MODES[0];
  const activeTtlLabel = SHARE_TTLS.find((t) => t.seconds === ttl)?.label ?? "7 days";
  const statusCopy = publicLinkBlocked
    ? MOTION_PUBLIC_LINK_REASON
    : mode === "public"
      ? "Anyone can open this link"
      : mode === "workspace"
        ? "Everyone in workspace can view"
        : "Only added people & groups";

  return (
    <section className="pz-sh" aria-label="Share this prism">
      <header className="pz-sh__head">
        <h2 className="pz-sh__title">Share this prism</h2>
        <div className="pz-sh__head-btns">
          {!publicLinkBlocked ? (
            <button
              type="button"
              className="pz-sh__iconbtn"
              aria-label="Link settings"
              aria-pressed={showSettings}
              title="Public link expiry"
              onClick={() => {
                setTab("share");
                setShowSettings((v) => !v);
              }}
            >
              <Icon name="settings" size={15} />
            </button>
          ) : null}
          <button
            type="button"
            className="pz-sh__iconbtn"
            aria-label="Close share"
            onClick={onClose}
          >
            <Icon name="x" size={15} />
          </button>
        </div>
      </header>

      <div className="pz-sh__body">
        <div className="pz-sh-card">
          <div className="pz-sh-card__thumb">
            <PrismCardCover kind={kind} />
          </div>
          <div className="pz-sh-card__info">
            <span className="pz-sh-card__name">{title}</span>
            <span className="pz-sh-card__sub">
              {HUMAN_KIND_LABELS[kind]} · v{version}
            </span>
          </div>
        </div>

        <div className="pz-sh-tabs" role="tablist" aria-label="Share or export">
          <button
            type="button"
            role="tab"
            aria-selected={tab === "share"}
            className="pz-sh-tab"
            onClick={() => setTab("share")}
          >
            Share
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "export"}
            className="pz-sh-tab"
            onClick={() => setTab("export")}
          >
            Export
          </button>
        </div>

        {tab === "share" ? (
          <>
            {showSettings ? (
              <div className="pz-sh-settings">
                <span className="pz-sh-settings__label">Public link expires after</span>
                <div className="pz-sh-ttls">
                  {SHARE_TTLS.map((t) => (
                    <button
                      key={t.short}
                      type="button"
                      className="pz-sh-ttl"
                      aria-pressed={ttl === t.seconds}
                      onClick={() => {
                        setTtl(t.seconds);
                        setLinks(null);
                      }}
                    >
                      {t.label}
                    </button>
                  ))}
                </div>
              </div>
            ) : null}

            <ShareAccessList
              grants={access.grants}
              directory={access.directory}
              currentUserId={access.currentUserId}
              busy={busy}
              inviteRef={inviteRef}
              onGrant={upsertGrant}
              onRevoke={removeGrant}
            />

            <div className="pz-sh-sec">
              <span className="pz-sh-sec__title">General access</span>
              <div className="pz-sh-drop">
                <button
                  type="button"
                  className="pz-sh-access"
                  aria-label="General access"
                  aria-haspopup="menu"
                  aria-expanded={modeMenuOpen}
                  disabled={busy}
                  onClick={() => setModeMenuOpen((v) => !v)}
                >
                  <span className="pz-sh-access__ico" aria-hidden="true">
                    <Icon name={activeMode?.icon ?? "lock"} size={15} />
                  </span>
                  <span className="pz-sh-access__text">
                    <span className="pz-sh-access__main">{activeMode?.label}</span>
                    <span className="pz-sh-access__hint">
                      {mode === "public"
                        ? `Pinned to v${version} · expires in ${activeTtlLabel}`
                        : activeMode?.desc}
                    </span>
                  </span>
                  <Icon name="chevron-down" size={14} />
                </button>
                {modeMenuOpen ? (
                  <div
                    className="pz-sh-menu pz-sh-menu--full"
                    role="menu"
                    aria-label="General access modes"
                  >
                    {accessModes.map((m) => (
                      <button
                        key={m.id}
                        type="button"
                        role="menuitemradio"
                        aria-checked={mode === m.id}
                        className="pz-sh-menu__row"
                        onClick={() => void selectMode(m.id)}
                      >
                        <Icon name={m.icon} size={14} />
                        <span className="pz-sh-person__text">
                          <span className="pz-sh-person__name">{m.label}</span>
                          <span className="pz-sh-person__sub">{m.desc}</span>
                        </span>
                        {mode === m.id ? <Icon name="check" size={13} /> : null}
                      </button>
                    ))}
                  </div>
                ) : null}
              </div>
            </div>

            {!publicLinkBlocked && mode === "public" && links ? (
              <input
                readOnly
                value={links.publicUrl}
                aria-label="Public link"
                className="pz-sh-url"
                onFocus={(e) => e.currentTarget.select()}
              />
            ) : null}

            {error ? (
              <p className="pz-error" role="alert">
                {error}
              </p>
            ) : null}
          </>
        ) : (
          <>
            {serverExport}
            <div className="pz-sh-callout">
              <div className="pz-sh-callout__head">
                <Icon name="users" size={15} />
                <span>Sending this to someone?</span>
              </div>
              <p className="pz-sh-callout__desc">
                Share the link instead of a file so they can view it cleanly in any browser.
              </p>
              <div className="pz-sh-callout__acts">
                <Button
                  size="sm"
                  variant="primary"
                  disabled={busy || publicLinkBlocked}
                  title={publicLinkBlocked ? MOTION_PUBLIC_LINK_REASON : undefined}
                  icon={<Icon name={copied ? "check" : "copy"} size={13} />}
                  onClick={() => void copyLink(true)}
                >
                  {copied ? "Copied!" : busy ? "Creating…" : "Copy link"}
                </Button>
                <Button
                  size="sm"
                  variant="secondary"
                  icon={<Icon name="users" size={13} />}
                  onClick={() => {
                    setTab("share");
                    setTimeout(() => inviteRef.current?.focus(), 0);
                  }}
                >
                  Invite people
                </Button>
              </div>
              <span className="pz-sh__status">{statusCopy}</span>
            </div>

            {exportItems.length > 0 ? (
              <div className="pz-sh-exports" role="menu" aria-label="Export formats">
                {exportItems.map((item) => {
                  const meta = exportMeta(item);
                  return (
                    <button
                      key={item.id}
                      type="button"
                      role="menuitem"
                      className="pz-sh-exp"
                      onClick={() => {
                        void item.run();
                        onClose();
                      }}
                    >
                      <span
                        className={
                          meta.isPdf ? "pz-sh-exp__badge pz-sh-exp__badge--pdf" : "pz-sh-exp__badge"
                        }
                      >
                        {meta.badge}
                      </span>
                      <span className="pz-sh-exp__meta">
                        <span className="pz-sh-exp__label">{item.label}</span>
                        <span className="pz-sh-exp__sub">{meta.subtitle}</span>
                      </span>
                      <CanvasGlyph name="download" size={15} className="pz-sh-exp__dl" />
                    </button>
                  );
                })}
              </div>
            ) : null}
          </>
        )}
      </div>

      {tab === "share" ? (
        <footer className="pz-sh__foot">
          <span className="pz-sh__status">{statusCopy}</span>
          <Button
            size="sm"
            variant="secondary"
            disabled={busy}
            icon={<Icon name={copied ? "check" : "copy"} size={13} />}
            onClick={() => void copyLink()}
          >
            {copied ? "Copied!" : busy ? "Working…" : "Copy link"}
          </Button>
        </footer>
      ) : null}
    </section>
  );
}
