import type { KbCapabilitiesDto } from "@rantai/api-client";
import { cx } from "@rantai/ui";

function titleCase(s: string): string {
  return s ? `${s[0]?.toUpperCase()}${s.slice(1)}` : s;
}

/** `RantAI-KB · Studio` for the remote engine, `Local FTS` for the built-in fallback. */
export function engineLabel(caps: Pick<KbCapabilitiesDto, "backend" | "tier">): string {
  if (caps.backend === "rantai_kb") {
    return caps.tier ? `RantAI-KB · ${titleCase(caps.tier)}` : "RantAI-KB";
  }
  return "Local FTS";
}

/** Calm status pill for the Knowledge header: engine, health, OCR and how many formats it reads. */
export function KbEnginePill({ caps }: { caps: KbCapabilitiesDto }) {
  const formats = caps.extensions.length;
  const title = [
    engineLabel(caps),
    caps.version ? (/^\d/.test(caps.version) ? `v${caps.version}` : caps.version) : "",
    caps.healthy ? "healthy" : "unreachable",
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <span className="kb-engine" title={title} aria-label={`Knowledge engine: ${title}`}>
      <span
        className={cx("kb-engine__dot", caps.healthy ? "is-ok" : "is-down")}
        aria-hidden="true"
      />
      <span className="kb-engine__name">{engineLabel(caps)}</span>
      {caps.supportsOcr ? <span className="kb-engine__tag">OCR</span> : null}
      {formats > 0 ? (
        <span className="kb-engine__meta">
          {formats} {formats === 1 ? "format" : "formats"}
        </span>
      ) : null}
    </span>
  );
}
