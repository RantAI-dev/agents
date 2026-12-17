// Prism kinds, starter bodies, manifests with real SHA-256 digests, and the server calls behind
// the gallery and the studio.

import {
  ApiRequestError,
  type CodeLanguage,
  type PrismDetailDto,
  type PrismDto,
  type PrismKind,
  type PrismVersionDto,
  type RantaiApi,
  type ValidateDeckResponse,
} from "@rantai/api-client";
import type { components } from "@rantai/contracts";
import { newKey } from "./motion/composer";
import { starterScene } from "./motion/starter";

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
  "motion",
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
  motion: "Motion",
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
  motion: { path: "motion.json", contentType: "application/json" },
};

const CODE_FILES: Record<CodeLanguage, { path: string; contentType: string }> = {
  python: { path: "main.py", contentType: "text/x-python" },
  javascript: { path: "main.js", contentType: "text/javascript" },
  typescript: { path: "main.ts", contentType: "text/plain" },
};

function fileFor(kind: PrismKind, language?: CodeLanguage | null) {
  return kind === "code" && language ? CODE_FILES[language] : FILES[kind];
}

/** The entry file; `code` Prisms name theirs after the runtime so the server runs the right one. */
export function entryFileFor(kind: PrismKind, language?: CodeLanguage | null): string {
  return fileFor(kind, language).path;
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
    case "motion":
      return `${JSON.stringify(starterScene(t), null, 2)}\n`;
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
export async function manifestFor(
  kind: PrismKind,
  body: string,
  language?: CodeLanguage | null,
): Promise<ManifestFileEntry[]> {
  const file = fileFor(kind, language);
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

/**
 * The published version: the one its card, a new link and a copy show. `null` while no version
 * has passed its check; the newest is still there to open and fix.
 */
export function shownVersion(prism: PrismDto): number | null {
  // A server from before the published head sends only `currentVersion`.
  if (prism.publishedVersion === undefined) return prism.currentVersion ?? prism.latestVersion;
  return prism.publishedVersion;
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

/**
 * Models leave fields out or give them the wrong type, so a slide is drawn with what it has: no
 * heading, no bullets, or no speaker notes when those are missing or not text.
 */
export function parseDeck(body: string): DeckDocument | null {
  try {
    const deck = JSON.parse(body) as Partial<DeckDocument> | null;
    if (typeof deck?.title !== "string" || !Array.isArray(deck.slides)) return null;
    if (deck.slides.some((s: unknown) => typeof s !== "object" || s === null)) return null;
    const slides = deck.slides.map((s) => ({
      ...s,
      heading: typeof s.heading === "string" ? s.heading : "",
      bullets: Array.isArray(s.bullets) ? s.bullets.map(String) : [],
      speakerNotes: typeof s.speakerNotes === "string" ? s.speakerNotes : undefined,
    }));
    return { ...deck, slides } as DeckDocument;
  } catch {
    return null;
  }
}

// ---- Server calls ----

export async function loadPrisms(api: RantaiApi, query?: string): Promise<PrismDto[]> {
  const out: PrismDto[] = [];
  let cursor: string | undefined;
  const q = query?.trim() || undefined;
  for (let i = 0; i < 10; i++) {
    const page = await api.listPrisms(cursor, q);
    out.push(...page.data);
    if (!page.nextCursor) break;
    cursor = page.nextCursor;
  }
  return out;
}

export async function createPrismFrom(
  api: RantaiApi,
  input: {
    title: string;
    kind: PrismKind;
    designSystemId?: string | null;
    idempotencyKey?: string;
  },
): Promise<PrismDto> {
  const title = input.title.trim() || "Untitled";
  const bodyContent = starterBody(input.kind, title);
  const key = input.kind === "motion" ? (input.idempotencyKey ?? newKey()) : undefined;
  return api.createPrism(
    {
      title,
      kind: input.kind,
      bodyContent,
      entryFile: entryFileFor(input.kind),
      files: await manifestFor(input.kind, bodyContent),
      ...(input.designSystemId ? { designSystemId: input.designSystemId } : {}),
    },
    key,
  );
}

export async function duplicatePrismFrom(
  api: RantaiApi,
  id: string,
  options: { title?: string; version?: number } = {},
): Promise<PrismDto> {
  return api.duplicatePrism(id, options);
}

/** The Prism moved on since the editor's base version; the save was refused, nothing changed. */
export class PrismConflictError extends Error {
  constructor(readonly expectedBaseVersion: number) {
    super(`This Prism changed since v${expectedBaseVersion}. Reload to see the latest version.`);
    this.name = "PrismConflictError";
  }
}

export interface SaveOptions {
  /** Optimistic lock: the server answers 409 when the Prism is no longer at this version. */
  expectedBaseVersion?: number | null;
  /** An AI wrote it: it is published only once it passes its check. */
  byAi?: boolean;
}

export async function saveVersion(
  api: RantaiApi,
  id: string,
  bodyContent: string,
  options: SaveOptions = {},
): Promise<PrismVersionDto> {
  const { expectedBaseVersion = null, byAi = false } = options;
  try {
    return await api.createPrismVersion(id, {
      // No entry file: the version keeps the one before it, and with it a script's language.
      bodyContent,
      ...(expectedBaseVersion !== null ? { expectedBaseVersion } : {}),
      ...(byAi ? { origin: "ai" as const } : {}),
    });
  } catch (err) {
    if (err instanceof ApiRequestError && err.status === 409 && expectedBaseVersion !== null) {
      throw new PrismConflictError(expectedBaseVersion);
    }
    throw err;
  }
}

export async function patchVersion(
  api: RantaiApi,
  id: string,
  baseHtml: string,
  rid: string,
  replaceInnerHtml: string,
  expectedBaseVersion?: number | null,
): Promise<PrismVersionDto> {
  try {
    return await api.createPrismVersion(id, {
      baseHtml,
      patch: [{ rid, replaceInnerHtml }],
      ...(expectedBaseVersion !== null && expectedBaseVersion !== undefined
        ? { expectedBaseVersion }
        : {}),
    });
  } catch (err) {
    if (
      err instanceof ApiRequestError &&
      err.status === 409 &&
      expectedBaseVersion !== null &&
      expectedBaseVersion !== undefined
    ) {
      throw new PrismConflictError(expectedBaseVersion);
    }
    throw err;
  }
}

export interface ShareLinks {
  publicUrl: string;
  /** Null when the signed preview could not be minted; the public link still stands. */
  previewUrl: string | null;
  expiresAt: string | null;
  /** The exact immutable version the public link serves. */
  version: number;
}

/** A public link pinned to `version` (never silently "latest"), plus a signed preview. */
export async function sharePrism(
  api: RantaiApi,
  id: string,
  version: number,
  ttlSeconds: number | null = null,
): Promise<ShareLinks> {
  const [link, preview] = await Promise.allSettled([
    api.createPrismPublicLink(id, { version, ...(ttlSeconds ? { ttlSeconds } : {}) }),
    api.createPrismPreviewUrl(id, { version }),
  ]);
  if (link.status === "rejected") throw link.reason;
  return {
    publicUrl: link.value.url,
    previewUrl: preview.status === "fulfilled" ? preview.value.previewUrl : null,
    expiresAt: link.value.expiresAt ?? null,
    version: link.value.version ?? version,
  };
}

export type DeckCheck =
  | { kind: "invalid-json" }
  | { kind: "checked"; result: ValidateDeckResponse };

export async function validatePrismDeck(
  api: RantaiApi,
  body: string,
  auditInBrowser = false,
): Promise<DeckCheck> {
  if (!parseDeck(body)) return { kind: "invalid-json" };
  // The check gets the deck as saved, so fields `parseDeck` fills in are still reported.
  const deck = JSON.parse(body) as DeckDocument;
  return {
    kind: "checked",
    result: await api.validateDeck({ deck, ...(auditInBrowser ? { auditInBrowser } : {}) }),
  };
}

export function violationText(v: ValidateDeckResponse["layoutViolations"][number]): string {
  if (typeof v === "string") return v.replaceAll("_", " ");
  if ("console_error" in v) return `Console error: ${v.console_error}`;
  if ("uncaught_exception" in v) return `Uncaught exception: ${v.uncaught_exception}`;
  if ("horizontal_overflow" in v) return `Horizontal overflow: ${v.horizontal_overflow}px`;
  return `Clipped element: ${v.clipped_element}`;
}
