import type { RantaiApi } from "@rantai/api-client";
import { Badge, Button } from "@rantai/ui";
import { useState } from "react";
import { SharePanel } from "./StudioPanels";
import { type ShareLinks, sharePrism } from "./prismModel";

export const SHARE_TTLS: readonly { label: string; seconds: number }[] = [
  { label: "1 hour", seconds: 3600 },
  { label: "1 day", seconds: 86_400 },
  { label: "7 days", seconds: 604_800 },
  { label: "30 days", seconds: 2_592_000 },
];

export interface SharePopoverProps {
  api: RantaiApi;
  prismId: string;
  /** The version on screen; the link is pinned to it, never to "latest". */
  version: number;
  onClose: () => void;
  initialLinks?: ShareLinks;
}

/** Pick an expiry, mint a public link for exactly `version`, then copy it. */
export function SharePopover({ api, prismId, version, onClose, initialLinks }: SharePopoverProps) {
  const [ttl, setTtl] = useState<number>(604_800);
  const [links, setLinks] = useState<ShareLinks | null>(initialLinks ?? null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (links) return <SharePanel links={links} onClose={onClose} />;

  const create = () => {
    setBusy(true);
    setError(null);
    sharePrism(api, prismId, version, ttl)
      .then(setLinks, () => setError("Couldn't create a link. Try again."))
      .finally(() => setBusy(false));
  };

  return (
    <section className="pz-panel pz-share" aria-label="Share this version">
      <span className="pz-share__pin">
        <Badge tone="accent">v{version}</Badge>
        <span className="pz-muted">Share exactly this version.</span>
      </span>
      <fieldset className="pz-field">
        <legend>Link expires</legend>
        <div className="pc-seg">
          {SHARE_TTLS.map((t) => (
            <button
              key={t.label}
              type="button"
              aria-pressed={ttl === t.seconds}
              className="pc-seg__btn"
              onClick={() => setTtl(t.seconds)}
            >
              {t.label}
            </button>
          ))}
        </div>
      </fieldset>
      {error ? (
        <p className="pz-error" role="alert">
          {error}
        </p>
      ) : null}
      <div className="pz-form__actions">
        <Button variant="ghost" size="sm" onClick={onClose}>
          Cancel
        </Button>
        <Button variant="primary" size="sm" disabled={busy} onClick={create}>
          {busy ? "Creating…" : `Create v${version} link`}
        </Button>
      </div>
    </section>
  );
}
