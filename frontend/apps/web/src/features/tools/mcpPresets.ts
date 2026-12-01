import type { PixelGlyph } from "@rantai/ui";
import type { CredentialMode } from "./tools";

export interface McpPreset {
  id: string;
  name: string;
  tagline: string;
  endpointUrl: string;
  credentialMode: CredentialMode;
  recommendedAuth: "bearer" | "api_key" | "oauth2" | "custom_headers";
  authHint: string;
  glyph: PixelGlyph;
}

/** Curated Streamable HTTP MCP presets for one-click server setup alongside custom endpoints. */
export const MCP_PRESETS: readonly McpPreset[] = [
  {
    id: "github",
    name: "GitHub",
    tagline: "Issues, PRs, code search, and repo automation",
    endpointUrl: "https://api.githubcopilot.com/mcp/",
    credentialMode: "personal",
    recommendedAuth: "bearer",
    authHint: "Use a fine-grained GitHub Personal Access Token (PAT) as a Bearer token.",
    glyph: "workflow",
  },
  {
    id: "linear",
    name: "Linear",
    tagline: "Issues, cycles, projects, and triage updates",
    endpointUrl: "https://mcp.linear.app/mcp",
    credentialMode: "personal",
    recommendedAuth: "bearer",
    authHint: "Paste a Linear API key or connect via OAuth 2.1.",
    glyph: "auto",
  },
  {
    id: "notion",
    name: "Notion",
    tagline: "Workspace pages, databases, and comments",
    endpointUrl: "https://mcp.notion.com/mcp",
    credentialMode: "personal",
    recommendedAuth: "bearer",
    authHint: "Use a Notion internal integration token or OAuth 2.1.",
    glyph: "browser",
  },
  {
    id: "sentry",
    name: "Sentry",
    tagline: "Error triage, stack traces, and release diagnostics",
    endpointUrl: "https://mcp.sentry.dev/mcp",
    credentialMode: "tenant_service",
    recommendedAuth: "bearer",
    authHint: "Use a read-scoped Sentry org auth token.",
    glyph: "shield",
  },
  {
    id: "stripe",
    name: "Stripe",
    tagline: "Customers, invoices, subscriptions, and payment lookup",
    endpointUrl: "https://mcp.stripe.com",
    credentialMode: "tenant_service",
    recommendedAuth: "bearer",
    authHint: "Use a restricted Stripe key; keep write tools on 'Ask before running'.",
    glyph: "slides",
  },
  {
    id: "custom",
    name: "Custom MCP",
    tagline: "Any HTTPS Streamable HTTP (2025-03-26) MCP server",
    endpointUrl: "",
    credentialMode: "personal",
    recommendedAuth: "bearer",
    authHint: "Supports Bearer tokens, API key headers, custom headers, or OAuth 2.1.",
    glyph: "globe",
  },
];
