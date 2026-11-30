import type { PrismKind, RantaiApi } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { useEffect, useRef, useState } from "react";
import type { MenuItem } from "./CanvasMenus";
import { copyText } from "./StudioPanels";
import { CanvasGlyph } from "./canvasGlyphs";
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

export interface SharePopoverProps {
  api: RantaiApi;
  prismId: string;
  /** The version on screen; the link is pinned to it, never to "latest". */
  version: number;
  title?: string;
  kind?: PrismKind;
  exports?: readonly MenuItem[];
  onClose: () => void;
  initialLinks?: ShareLinks;
  initialTab?: ShareTab;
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

/** Claude-style Share & Export popover: 1-click Copy link + clean Export list. */
export function SharePopover({
  api,
  prismId,
  version,
  title = "Untitled Prism",
  kind = "react",
  exports: exportItems = [],
  onClose,
  initialLinks,
  initialTab = "share",
}: SharePopoverProps) {
  const [tab, setTab] = useState<ShareTab>(initialTab);
  const [ttl, setTtl] = useState<number>(604_800);
  const [showSettings, setShowSettings] = useState(false);
  const [publicAccess, setPublicAccess] = useState(true);
  const [links, setLinks] = useState<ShareLinks | null>(initialLinks ?? null);
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);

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

  const copyLink = async () => {
    setError(null);
    if (links) {
      await copyText(links.publicUrl);
      flashCopied();
      return;
    }
    setBusy(true);
    try {
      const minted = await sharePrism(api, prismId, version, ttl);
      setLinks(minted);
      await copyText(minted.publicUrl);
      flashCopied();
    } catch {
      setError("Couldn't create a link. Try again.");
    } finally {
      setBusy(false);
    }
  };

  const activeTtlLabel = SHARE_TTLS.find((t) => t.seconds === ttl)?.label ?? "7 days";

  return (
    <section className="pz-sh" aria-label="Share this prism">
      <header className="pz-sh__head">
        <h2 className="pz-sh__title">Share this prism</h2>
        <div className="pz-sh__head-btns">
          <button
            type="button"
            className="pz-sh__iconbtn"
            aria-label="Link settings"
            aria-pressed={showSettings}
            title="Link expiry"
            onClick={() => {
              setTab("share");
              setShowSettings((v) => !v);
            }}
          >
            <Icon name="settings" size={15} />
          </button>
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
                <span className="pz-sh-settings__label">Link expires after</span>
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

            <div className="pz-sh-sec">
              <span className="pz-sh-sec__title">General access</span>
              <button
                type="button"
                className="pz-sh-access"
                onClick={() => setPublicAccess((v) => !v)}
              >
                <span className="pz-sh-access__ico" aria-hidden="true">
                  <Icon name={publicAccess ? "globe" : "lock"} size={15} />
                </span>
                <span className="pz-sh-access__text">
                  <span className="pz-sh-access__main">
                    {publicAccess ? "Anyone with the link" : "Only you"}
                  </span>
                  <span className="pz-sh-access__hint">
                    {publicAccess
                      ? `Pinned to v${version} · expires in ${activeTtlLabel}`
                      : "Switch to public to create a shareable link"}
                  </span>
                </span>
                <Icon name="chevron-down" size={14} />
              </button>
            </div>

            {links ? (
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
                  disabled={busy}
                  icon={<Icon name={copied ? "check" : "copy"} size={13} />}
                  onClick={() => void copyLink()}
                >
                  {copied ? "Copied!" : busy ? "Creating…" : "Copy link"}
                </Button>
              </div>
              <span className="pz-sh__status">Anyone can open this link</span>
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
          <span className="pz-sh__status">
            {publicAccess ? "Anyone can open this link" : "Private to your workspace"}
          </span>
          <Button
            size="sm"
            variant="secondary"
            disabled={!publicAccess || busy}
            icon={<Icon name={copied ? "check" : "copy"} size={13} />}
            onClick={() => void copyLink()}
          >
            {copied ? "Copied!" : busy ? "Creating…" : "Copy link"}
          </Button>
        </footer>
      ) : null}
    </section>
  );
}
