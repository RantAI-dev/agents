import { Badge, Button, Icon } from "@rantai/ui";
import { useEffect, useRef, useState } from "react";
import { type DeckCheck, type ShareLinks, violationText } from "./prismModel";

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
      {[
        { label: "Public link", url: links.publicUrl, hint: "Anyone with the link can view." },
        { label: "Signed preview", url: links.previewUrl, hint: "Short-lived, for reviewers." },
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

export function DeckResult({ check, onClose }: { check: DeckCheck; onClose: () => void }) {
  const lines: string[] =
    check.kind === "invalid-json"
      ? ["The source isn't a valid deck JSON document."]
      : [
          ...(check.result.deckError ?? []).map((e) => `${e.field}: ${e.message}`),
          ...check.result.layoutViolations.map(violationText),
        ];
  const passed = check.kind === "checked" && check.result.valid && check.result.layoutOk;
  return (
    <output className="pz-panel" aria-label="Deck validation">
      <Badge tone={passed ? "success" : "danger"} dot>
        {passed ? "Deck passes" : "Deck has problems"}
      </Badge>
      {lines.length > 0 ? (
        <ul className="pz-violations">
          {lines.map((l) => (
            <li key={l}>{l}</li>
          ))}
        </ul>
      ) : null}
      <Button variant="ghost" size="sm" onClick={onClose}>
        Done
      </Button>
    </output>
  );
}
