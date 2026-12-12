import { Icon } from "@rantai/ui";
import type { ReactNode } from "react";
import { MCP_LOGOS, type McpLogoArt } from "./mcpLogos";

/**
 * Matches on the https host, never on the server's name: anyone can call a custom server "GitHub",
 * and a vendor logo there would vouch for an endpoint the vendor does not run.
 */
export function mcpLogoFor(endpointUrl: string): McpLogoArt | null {
  try {
    const url = new URL(endpointUrl);
    if (url.protocol !== "https:" || url.port !== "") return null;
    return Object.hasOwn(MCP_LOGOS, url.hostname) ? (MCP_LOGOS[url.hostname] ?? null) : null;
  } catch {
    return null;
  }
}

export interface McpLogoProps {
  endpointUrl: string;
  size?: number;
  /** Shown for a server without a known vendor. Default: the generic server icon. */
  fallback?: ReactNode;
}

/** The vendor's logo for a known MCP endpoint. Decorative: the name always stands next to it. */
export function McpLogo({ endpointUrl, size = 18, fallback }: McpLogoProps) {
  const art = mcpLogoFor(endpointUrl);
  if (!art) return fallback ?? <Icon name="server" size={15} />;
  return (
    <svg viewBox={art.viewBox} width={size} height={size} aria-hidden="true" focusable="false">
      {art.paths.map((p) => (
        <path
          key={p.d}
          d={p.d}
          fill={p.fill ?? "var(--rai-text-primary)"}
          fillRule={p.evenOdd ? "evenodd" : undefined}
        />
      ))}
    </svg>
  );
}
