import { Badge, Button, Icon } from "@rantai/ui";
import { useEffect, useRef, useState } from "react";
import type { ShareLinks } from "./prismModel";

/** Resolves true only when the clipboard actually took the text. */
export async function copyText(text: string): Promise<boolean> {
  try {
    if (!navigator.clipboard) return false;
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

export function SharePanel({ links, onClose }: { links: ShareLinks; onClose: () => void }) {
  const [copied, setCopied] = useState<string | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(
    () => () => {
      if (timer.current) clearTimeout(timer.current);
    },
    [],
  );
  const copy = (label: string, url: string) =>
    void copyText(url).then((ok) => {
      setCopied(ok ? label : `${label}:failed`);
      if (timer.current) clearTimeout(timer.current);
      timer.current = setTimeout(() => setCopied(null), 1800);
    });
  return (
    <section className="pz-panel pz-share" aria-label="Share links">
      <span className="pz-share__pin">
        <Badge tone="accent">v{links.version}</Badge>
        <span className="pz-muted">This exact version is shared, even after later edits.</span>
      </span>
      {[
        {
          label: "Public link",
          url: links.publicUrl,
          hint: `Anyone with the link sees v${links.version}.`,
        },
        ...(links.previewUrl
          ? [
              {
                label: "Signed preview",
                url: links.previewUrl,
                hint: "Short-lived, for reviewers.",
              },
            ]
          : []),
      ].map((row) => (
        <div key={row.label} className="pz-link">
          <span className="pz-link__label">{row.label}</span>
          <span className="pz-link__row">
            <input readOnly value={row.url} aria-label={row.label} className="pz-link__url" />
            <Button
              size="sm"
              aria-label={`Copy ${row.label.toLowerCase()}`}
              icon={<Icon name={copied === row.label ? "check" : "copy"} size={14} />}
              onClick={() => copy(row.label, row.url)}
            >
              {copied === row.label
                ? "Copied"
                : copied === `${row.label}:failed`
                  ? "Copy failed"
                  : "Copy"}
            </Button>
          </span>
          <span className="pz-muted">{row.hint}</span>
        </div>
      ))}
      {links.expiresAt ? (
        <span className="pz-muted">Expires {new Date(links.expiresAt).toLocaleString()}</span>
      ) : null}
      <Button variant="ghost" size="sm" onClick={onClose}>
        Done
      </Button>
    </section>
  );
}
