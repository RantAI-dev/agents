import type { McpCatalogItemDto } from "@rantai/api-client";
import { Badge, Button, type PixelGlyph, PixelIcon } from "@rantai/ui";
import { McpLogo } from "./McpLogo";

const VALID_GLYPHS: ReadonlySet<PixelGlyph> = new Set([
  "mascot",
  "spy",
  "shield",
  "browser",
  "globe",
  "slides",
  "workflow",
  "auto",
]);

export function toPixelGlyph(raw: string): PixelGlyph {
  if (VALID_GLYPHS.has(raw as PixelGlyph)) return raw as PixelGlyph;
  if (raw === "design") return "slides";
  if (raw === "compass") return "globe";
  return "globe";
}

export interface McpCatalogGridProps {
  items: readonly McpCatalogItemDto[];
  loading?: boolean;
  connectingId: string | null;
  busy: boolean;
  onConnect: (item: McpCatalogItemDto) => void;
}

function authBadgeLabel(item: McpCatalogItemDto): string {
  if (item.authMode === "none") return "Open · No login";
  if (item.supportsOneClickOauth) return "One-click OAuth";
  if (item.authCapabilities?.includes("bearer_token")) return "Token / OAuth";
  return "OAuth";
}

/** Built-in MCP integrations available to add (already-connected apps live in Connected Servers). */
export function McpCatalogGrid({
  items,
  loading = false,
  connectingId,
  busy,
  onConnect,
}: McpCatalogGridProps) {
  if (loading && items.length === 0) {
    return (
      <div className="tl-catalog" aria-busy="true" aria-label="Loading built-in integrations">
        <div className="tl-section__head">
          <h2 className="tl-heading">Available integrations</h2>
        </div>
        <div className="tl-catalog__grid">
          <div className="tl-skel tl-skel--card" />
          <div className="tl-skel tl-skel--card" />
          <div className="tl-skel tl-skel--card" />
        </div>
      </div>
    );
  }

  const available = items.filter((item) => item.enabledByAdmin && !item.connectedServerId);
  if (available.length === 0) return null;

  return (
    <div className="tl-catalog">
      <div className="tl-section__head">
        <h2 className="tl-heading">Available integrations</h2>
        <span className="tl-note">Connect workspace-approved MCP apps</span>
      </div>
      <ul className="tl-catalog__grid" aria-label="Built-in MCP integrations">
        {available.map((item) => {
          const isConnecting = connectingId === item.id;
          const needsSignIn =
            (item.connectionStatus === "needs_auth" || item.connectionStatus === "needs_reauth") &&
            Boolean(item.connectedServerId);
          return (
            <li key={item.id} className="tl-app">
              <div className="tl-app__top">
                <span className="tl-app__icon" aria-hidden="true">
                  <McpLogo
                    endpointUrl={item.endpointUrl}
                    size={20}
                    fallback={<PixelIcon glyph={toPixelGlyph(item.glyph)} size={22} />}
                  />
                </span>
                <div className="tl-app__info">
                  <span className="tl-app__name">{item.name}</span>
                  <span className="tl-app__desc">{item.description}</span>
                </div>
              </div>
              <div className="tl-app__foot">
                {needsSignIn ? (
                  <Badge tone="warning" dot>
                    Sign in required
                  </Badge>
                ) : (
                  <Badge tone="neutral">{authBadgeLabel(item)}</Badge>
                )}

                <Button
                  size="sm"
                  variant="primary"
                  disabled={busy || isConnecting}
                  aria-label={needsSignIn ? `Sign in to ${item.name}` : `Connect ${item.name}`}
                  onClick={() => onConnect(item)}
                >
                  {isConnecting ? "Connecting…" : needsSignIn ? "Sign in" : "Connect"}
                </Button>
              </div>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
