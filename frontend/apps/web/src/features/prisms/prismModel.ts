// Prism kinds, starter bodies, manifests with real SHA-256 digests, and the server calls behind
// the gallery and the studio.

import type {
  PrismDetailDto,
  PrismDto,
  PrismKind,
  PrismVersionDto,
  RantaiApi,
  ValidateDeckResponse,
} from "@rantai/api-client";
import type { components } from "@rantai/contracts";

export type DeckDocument = components["schemas"]["DeckDocument"];
export type ManifestFileEntry = components["schemas"]["ManifestFileEntry"];
export type KindFilter = "all" | PrismKind;

export const PRISM_KINDS: readonly PrismKind[] = [
  "html",
  "react",
  "markdown",
  "mermaid",
  "svg",
  "deck",
  "code",
];
export const KIND_FILTERS: readonly KindFilter[] = ["all", ...PRISM_KINDS];

export const KIND_LABELS: Record<PrismKind, string> = {
  html: "HTML",
  react: "React",
  markdown: "Markdown",
  mermaid: "Mermaid",
  svg: "SVG",
  deck: "Deck",
  code: "Code",
};

export function asPrismKind(kind: string): PrismKind {
  return (PRISM_KINDS as readonly string[]).includes(kind) ? (kind as PrismKind) : "code";
}

const FILES: Record<PrismKind, { path: string; contentType: string }> = {
  html: { path: "index.html", contentType: "text/html" },
  react: { path: "App.tsx", contentType: "text/tsx" },
  markdown: { path: "README.md", contentType: "text/markdown" },
  mermaid: { path: "diagram.mmd", contentType: "text/vnd.mermaid" },
  svg: { path: "image.svg", contentType: "image/svg+xml" },
  deck: { path: "deck.json", contentType: "application/json" },
  code: { path: "main.ts", contentType: "text/plain" },
};

export function entryFileFor(kind: PrismKind): string {
  return FILES[kind].path;
}

export function starterBody(kind: PrismKind, title: string): string {
  const t = title.trim() || "Untitled";
  switch (kind) {
    case "html":
      return `<!doctype html>\n<html>\n  <body>\n    <h1 data-rid="title">${escapeHtml(t)}</h1>\n    <p data-rid="intro">Start here.</p>\n  </body>\n</html>\n`;
    case "react":
      return `export default function App() {\n  return <h1>${t.replace(/[{}<>]/g, "")}</h1>;\n}\n`;
    case "markdown":
      return `# ${t}\n\nStart writing here.\n`;
    case "mermaid":
      return "flowchart LR\n  A[Start] --> B[Next]\n";
    case "svg":
      return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><text x="10" y="55">${escapeHtml(t)}</text></svg>\n`;
    case "deck":
      return `${JSON.stringify(starterDeck(t), null, 2)}\n`;
    case "code":
      return `// ${t}\n`;
  }
}

function starterDeck(title: string): DeckDocument {
  return {
    title,
    themeId: "default",
    aspectRatio: "16:9",
    slides: [{ slideNumber: 1, layoutKind: "title", heading: title, bullets: [] }],
  };
}

export function escapeHtml(text: string): string {
  return text
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

export async function sha256Hex(text: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

/** One entry per file; size and digest are over the UTF-8 bytes the server stores. */
export async function manifestFor(kind: PrismKind, body: string): Promise<ManifestFileEntry[]> {
  const file = FILES[kind];
  return [
    {
      path: file.path,
      contentType: file.contentType,
      sizeBytes: new TextEncoder().encode(body).byteLength,
      sha256Hex: await sha256Hex(body),
    },
  ];
}

export function filterPrisms(
  prisms: readonly PrismDto[],
  kind: KindFilter,
  query: string,
): PrismDto[] {
  const q = query.trim().toLowerCase();
  return prisms.filter(
    (p) => (kind === "all" || p.kind === kind) && (!q || p.title.toLowerCase().includes(q)),
  );
}

export function latestVersion(detail: PrismDetailDto): PrismVersionDto | null {
  let best: PrismVersionDto | null = null;
  for (const v of detail.versions) if (!best || v.version > best.version) best = v;
  return best;
}

/** `data-rid` anchors in an HTML body, in document order, for the patch picker. */
export function ridsIn(body: string): string[] {
  const out: string[] = [];
  for (const m of body.matchAll(/data-rid\s*=\s*["']([^"']+)["']/g)) {
    if (m[1] && !out.includes(m[1])) out.push(m[1]);
  }
  return out;
}

export function parseDeck(body: string): DeckDocument | null {
  try {
    const value: unknown = JSON.parse(body);
    if (typeof value !== "object" || value === null) return null;
    const deck = value as Partial<DeckDocument>;
    return Array.isArray(deck.slides) && typeof deck.title === "string"
      ? (deck as DeckDocument)
      : null;
  } catch {
    return null;
  }
}

// ---- Server calls ----

export async function loadPrisms(api: RantaiApi): Promise<PrismDto[]> {
  const out: PrismDto[] = [];
  let cursor: string | undefined;
  for (let i = 0; i < 10; i++) {
    const page = await api.listPrisms(cursor);
    out.push(...page.data);
    if (!page.nextCursor) break;
    cursor = page.nextCursor;
  }
  return out;
}

export async function createPrismFrom(
  api: RantaiApi,
  input: { title: string; kind: PrismKind },
): Promise<PrismDto> {
  const title = input.title.trim() || "Untitled";
  const bodyContent = starterBody(input.kind, title);
  return api.createPrism({
    title,
    kind: input.kind,
    bodyContent,
    entryFile: entryFileFor(input.kind),
    files: await manifestFor(input.kind, bodyContent),
  });
}

export async function saveVersion(
  api: RantaiApi,
  id: string,
  kind: PrismKind,
  bodyContent: string,
): Promise<PrismVersionDto> {
  return api.createPrismVersion(id, {
    bodyContent,
    entryFile: entryFileFor(kind),
    files: await manifestFor(kind, bodyContent),
  });
}

export function patchVersion(
  api: RantaiApi,
  id: string,
  baseHtml: string,
  rid: string,
  replaceInnerHtml: string,
): Promise<PrismVersionDto> {
  return api.createPrismVersion(id, { baseHtml, patch: [{ rid, replaceInnerHtml }] });
}

export interface ShareLinks {
  publicUrl: string;
  previewUrl: string;
  expiresAt: string | null;
}

export async function sharePrism(api: RantaiApi, id: string, version: number): Promise<ShareLinks> {
  const [link, preview] = await Promise.all([
    api.createPrismPublicLink(id, {}),
    api.createPrismPreviewUrl(id, { version }),
  ]);
  return { publicUrl: link.url, previewUrl: preview.previewUrl, expiresAt: link.expiresAt ?? null };
}

export type DeckCheck =
  | { kind: "invalid-json" }
  | { kind: "checked"; result: ValidateDeckResponse };

export async function validatePrismDeck(api: RantaiApi, body: string): Promise<DeckCheck> {
  const deck = parseDeck(body);
  if (!deck) return { kind: "invalid-json" };
  return { kind: "checked", result: await api.validateDeck({ deck }) };
}

export function violationText(v: ValidateDeckResponse["layoutViolations"][number]): string {
  if (typeof v === "string") return v.replaceAll("_", " ");
  if ("console_error" in v) return `Console error: ${v.console_error}`;
  if ("uncaught_exception" in v) return `Uncaught exception: ${v.uncaught_exception}`;
  if ("horizontal_overflow" in v) return `Horizontal overflow: ${v.horizontal_overflow}px`;
  return `Clipped element: ${v.clipped_element}`;
}
