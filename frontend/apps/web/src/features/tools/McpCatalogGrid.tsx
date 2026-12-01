import type { McpCatalogItemDto } from "@rantai/api-client";
import { Badge, Button, type PixelGlyph, PixelIcon } from "@rantai/ui";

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
  connectingId: string | null;
  busy: boolean;
  onConnect: (item: McpCatalogItemDto) => void;
  onManage: (serverId: string) => void;
}

/** Always-available built-in MCP apps (filtered by Admin policy) with 1-click OAuth connect. */
export function McpCatalogGrid({
  items,
  connectingId,
  busy,
  onConnect,
  onManage,
}: McpCatalogGridProps) {
  const available = items.filter((item) => item.enabledByAdmin);
  if (available.length === 0) return null;

  return (
    <div className="tl-catalog">
      <div className="tl-section__head">
        <span className="tl-eyebrow">Integrations</span>
        <span className="tl-conn__meta">Click to connect with one-click OAuth sign-in</span>
      </div>
      <ul className="tl-catalog__grid" aria-label="Built-in MCP integrations">
        {available.map((item) => {
          const isConnecting = connectingId === item.id;
          const connected =
            item.connectionStatus === "connected" && Boolean(item.connectedServerId);
          const needsSignIn =
            (item.connectionStatus === "needs_auth" || item.connectionStatus === "needs_reauth") &&
            Boolean(item.connectedServerId);
          return (
            <li key={item.id} className={`tl-app${connected ? " is-connected" : ""}`}>
              <div className="tl-app__top">
                <span className="tl-app__icon" aria-hidden="true">
                  <PixelIcon glyph={toPixelGlyph(item.glyph)} size={22} />
                </span>
                <div className="tl-app__info">
                  <span className="tl-app__name">{item.name}</span>
                  <span className="tl-app__desc">{item.description}</span>
                </div>
              </div>
              <div className="tl-app__foot">
                {connected ? (
                  <Badge tone="success" dot>
                    {item.toolCount > 0 ? `Connected · ${item.toolCount} tools` : "Connected"}
                  </Badge>
                ) : needsSignIn ? (
                  <Badge tone="warning" dot>
                    Sign in required
                  </Badge>
                ) : item.authMode === "none" ? (
                  <Badge tone="neutral">Open · No login</Badge>
                ) : (
                  <Badge tone="neutral">OAuth</Badge>
                )}

                <span className="tl-app__actions">
                  {connected && item.connectedServerId ? (
                    <Button
                      size="sm"
                      variant="ghost"
                      disabled={busy || isConnecting}
                      onClick={() => onManage(item.connectedServerId as string)}
                    >
                      Manage
                    </Button>
                  ) : (
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={busy || isConnecting}
                      onClick={() => onConnect(item)}
                    >
                      {isConnecting ? "Connecting…" : needsSignIn ? "Sign in" : "Connect"}
                    </Button>
                  )}
                </span>
              </div>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
