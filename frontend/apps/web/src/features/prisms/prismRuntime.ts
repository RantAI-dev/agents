// Pure rules behind the Prism canvas: the iframe bridge protocol, the console it feeds, the
// "Fix with AI" prompt, viewport presets, deck navigation, file names and the render cache.

import type {
  CodeLanguage,
  PrismIntent,
  PrismKind,
  PrismRef,
  RantaiApi,
  RunPrismCodeResponse,
} from "@rantai/api-client";
import { inferLanguage } from "../workspace/artifacts";

// ---- iframe bridge ----

/** What the sandboxed preview may tell its parent. Every field is untrusted diagnostics. */
export type BridgeMessage =
  | { type: "console"; level: "log" | "warn" | "error"; message: string }
  | { type: "error"; message: string; line: number | null }
  | { type: "ready" }
  | { type: "svg"; svg: string }
  | {
      type: "pick";
      xPct: number;
      yPct: number;
      selector: string;
      tagName: string;
      quotedText: string;
      openTag: string;
      nth: number | undefined;
      of: number | undefined;
    };

const MAX_TEXT = 2000;
const MAX_SVG = 2_000_000;

const count = (v: unknown) =>
  Number.isInteger(v) && (v as number) > 0 ? (v as number) : undefined;

function text(value: unknown, max = MAX_TEXT): string {
  return typeof value === "string" ? value.slice(0, max) : "";
}

/** Accepts only well-formed `{ source: "rantai-prism" }` messages; anything else is dropped. */
export function parseBridgeMessage(data: unknown): BridgeMessage | null {
  if (typeof data !== "object" || data === null) return null;
  const d = data as Record<string, unknown>;
  if (d.source !== "rantai-prism") return null;
  switch (d.type) {
    case "console": {
      const level = d.level === "warn" || d.level === "error" ? d.level : "log";
      return { type: "console", level, message: text(d.message) };
    }
    case "error":
      return {
        type: "error",
        message: text(d.message) || "Uncaught error",
        line: typeof d.line === "number" && Number.isFinite(d.line) ? d.line : null,
      };
    case "ready":
      return { type: "ready" };
    case "svg": {
      const svg = text(d.svg, MAX_SVG);
      return svg.trimStart().startsWith("<svg") ? { type: "svg", svg } : null;
    }
    case "pick": {
      const xPct = typeof d.xPct === "number" && Number.isFinite(d.xPct) ? d.xPct : 50;
      const yPct = typeof d.yPct === "number" && Number.isFinite(d.yPct) ? d.yPct : 50;
      return {
        type: "pick",
        xPct: Math.max(0, Math.min(100, xPct)),
        yPct: Math.max(0, Math.min(100, yPct)),
        selector: text(d.selector, 600),
        tagName: text(d.tagName, 32),
        quotedText: text(d.quotedText, 200),
        openTag: text(d.openTag, 300),
        nth: count(d.nth),
        of: count(d.of),
      };
    }
    default:
      return null;
  }
}

export interface ConsoleEntry {
  id: number;
  level: "log" | "warn" | "error";
  message: string;
}

export interface ConsoleState {
  entries: ConsoleEntry[];
  /** Uncaught errors and console.error calls; drives the Fix with AI affordance. */
  errors: string[];
  ready: boolean;
  svg: string | null;
}

export const EMPTY_CONSOLE: ConsoleState = { entries: [], errors: [], ready: false, svg: null };
const MAX_ENTRIES = 200;

export function consoleReducer(state: ConsoleState, msg: BridgeMessage | "reset"): ConsoleState {
  if (msg === "reset") return EMPTY_CONSOLE;
  const push = (level: ConsoleEntry["level"], message: string): ConsoleEntry[] =>
    [...state.entries, { id: (state.entries.at(-1)?.id ?? 0) + 1, level, message }].slice(
      -MAX_ENTRIES,
    );
  switch (msg.type) {
    case "console":
      return {
        ...state,
        entries: push(msg.level, msg.message),
        errors: msg.level === "error" ? [...state.errors, msg.message].slice(-20) : state.errors,
      };
    case "error": {
      const where = msg.line !== null ? ` (line ${msg.line})` : "";
      const line = `${msg.message}${where}`;
      return { ...state, entries: push("error", line), errors: [...state.errors, line].slice(-20) };
    }
    case "ready":
      return { ...state, ready: true };
    case "svg":
      return { ...state, svg: msg.svg };
    case "pick":
      return state;
  }
}

// ---- Fix with AI ----

export interface FixRequest {
  prismId: string;
  title: string;
  kind: PrismKind;
  version: number;
  /** Their own Prism, which they can certainly change. */
  owned: boolean;
  /** The diagnostics or structured review comments for AI to address. */
  error: string;
  /** `"error"` (default) frames as runtime/build fix; `"comments"` frames as review feedback. */
  mode?: "error" | "comments" | undefined;
  /** The person chose to put this older version back as the base of the fix. */
  restore?: boolean | undefined;
}

/** What the person asks for; the server adds the source and how to return it. */
export function fixPrompt(req: FixRequest): string {
  if (req.mode === "comments") {
    return [
      req.error.trim(),
      "",
      "Address every review comment above while preserving all working functionality and visual craft.",
    ].join("\n");
  }
  return [
    `The ${req.kind} artifact "${req.title}" (v${req.version}) fails with:`,
    "```",
    req.error.trim().slice(0, 4000),
    "```",
    "Find the cause and fix it.",
  ].join("\n");
}

/**
 * What goes with the prompt. Asking to edit a Prism shared for viewing is refused, so a shared one
 * goes as a versioned context ref so the backend attaches the exact version comments target.
 */
export function fixContext(req: FixRequest): {
  prismIds: string[];
  prismRefs?: PrismRef[];
  prismIntent?: PrismIntent;
} {
  if (!req.owned) {
    return {
      prismIds: [],
      prismRefs: [{ prismId: req.prismId, version: req.version }],
    };
  }
  return {
    prismIds: [],
    prismIntent: {
      edit: {
        prismId: req.prismId,
        version: req.version,
        ...(req.restore ? { restore: true } : {}),
      },
    },
  };
}

/** An edit of an older version than the head would drop what is current: the person picks. */
export function needsVersionChoice(req: FixRequest, head: number): boolean {
  return req.owned && req.version < head;
}

// ---- Viewports ----

export type ViewportId = "desktop" | "tablet" | "mobile";

export const VIEWPORTS: readonly { id: ViewportId; label: string; width: number | null }[] = [
  { id: "desktop", label: "Desktop", width: null },
  { id: "tablet", label: "Tablet · 768px", width: 768 },
  { id: "mobile", label: "Mobile · 390px", width: 390 },
];

export function viewportWidth(id: ViewportId): number | null {
  return VIEWPORTS.find((v) => v.id === id)?.width ?? null;
}

export function hasViewports(kind: PrismKind): boolean {
  return kind === "react" || kind === "html" || kind === "svg";
}

/** Kinds whose preview is the server-compiled bundle in a sandboxed iframe. */
export function isFrameKind(kind: PrismKind): boolean {
  return kind === "react" || kind === "html" || kind === "mermaid";
}

// ---- Deck navigation ----

/** The slide a key moves to, or null when the key is not a deck control. */
export function deckKeyStep(key: string, index: number, count: number): number | null {
  const last = Math.max(0, count - 1);
  switch (key) {
    case "ArrowRight":
    case "ArrowDown":
    case "PageDown":
    case " ":
      return Math.min(last, index + 1);
    case "ArrowLeft":
    case "ArrowUp":
    case "PageUp":
      return Math.max(0, index - 1);
    case "Home":
      return 0;
    case "End":
      return last;
    default:
      return null;
  }
}

// ---- Code runs ----

const LANG_FROM_FILE: Record<string, CodeLanguage> = {
  py: "python",
  js: "javascript",
  mjs: "javascript",
  ts: "typescript",
};

/** The runtime a code Prism starts on: its stored entry file first, then the source. */
export function codeLanguageOf(body: string, entryFile?: string | null): CodeLanguage {
  const ext = (entryFile ?? "").split(".").pop()?.toLowerCase() ?? "";
  return LANG_FROM_FILE[ext] ?? inferLanguage(body);
}

/** "Exit 0 · 280ms", "Timed out · 10.0s". */
export function runSummary(
  run: Pick<RunPrismCodeResponse, "exitCode" | "timedOut" | "durationMs" | "isIncomplete">,
) {
  const ms = run.durationMs;
  const took = ms >= 1000 ? `${(ms / 1000).toFixed(1)}s` : `${ms}ms`;
  if (run.timedOut) return `Timed out · ${took}`;
  return run.isIncomplete ? `Cut off · ${took}` : `Exit ${run.exitCode} · ${took}`;
}

/** A run that was cut off never said how it ended, so it did not succeed either. */
export function runFailed(
  run: Pick<RunPrismCodeResponse, "exitCode" | "timedOut" | "isIncomplete">,
): boolean {
  return run.timedOut || run.isIncomplete === true || run.exitCode !== 0;
}

const SKIPPED: Record<string, string> = {
  too_large: "over 10 MB",
  too_many: "more than 8 files",
  unsupported_type: "file type not supported",
  empty: "empty",
  hidden: "hidden file",
  unreadable: "couldn't be read",
  unsaved: "couldn't be saved",
};

export function skipReason(reason: string): string {
  return SKIPPED[reason] ?? "not kept";
}

export function runCode(
  api: RantaiApi,
  prismId: string,
  version: number,
  language: CodeLanguage,
  options?: { sessionId?: string; resetSession?: boolean },
): Promise<RunPrismCodeResponse> {
  return api.runPrismCode(prismId, {
    version,
    language,
    ...(options?.sessionId ? { sessionId: options.sessionId } : {}),
    ...(options?.resetSession ? { resetSession: true } : {}),
  });
}

// ---- Files ----

const EXT: Record<PrismKind, string> = {
  react: "tsx",
  html: "html",
  svg: "svg",
  mermaid: "mmd",
  deck: "json",
  markdown: "md",
  code: "txt",
  motion: "json",
};
const CODE_EXT: Record<CodeLanguage, string> = { python: "py", javascript: "js", typescript: "ts" };

export function sourceExtension(kind: PrismKind, language: CodeLanguage | null = null): string {
  return kind === "code" ? CODE_EXT[language ?? "python"] : EXT[kind];
}

export function fileBase(title: string): string {
  return (
    title
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 60) || "prism"
  );
}

export function downloadName(title: string, version: number, ext: string): string {
  return `${fileBase(title)}-v${version}.${ext}`;
}

/** Natural size of an SVG from width/height or its viewBox; 300×150 like a browser default. */
export function svgSize(svg: string): { width: number; height: number } {
  const root = /<svg\b[^>]*>/i.exec(svg)?.[0] ?? "";
  const num = (name: string) => {
    const m = new RegExp(`\\s${name}\\s*=\\s*["']\\s*([\\d.]+)(px)?\\s*["']`, "i").exec(root);
    return m ? Number(m[1]) : null;
  };
  const vb = /viewBox\s*=\s*["']\s*[-\d.]+[\s,]+[-\d.]+[\s,]+([\d.]+)[\s,]+([\d.]+)/i.exec(root);
  const width = num("width") ?? (vb ? Number(vb[1]) : 300);
  const height = num("height") ?? (vb ? Number(vb[2]) : 150);
  return { width: width || 300, height: height || 150 };
}

/**
 * The drawing with its version's theme inside, as the server exports it: an image has no page around
 * it, so `var(--ds-*)` finds nothing there. Comes first, so the drawing's own styles still win.
 */
export function themedSvg(svg: string, theme: Readonly<Record<string, string>> = {}): string {
  const vars = Object.entries(theme);
  if (vars.length === 0 || !svg.includes("--ds-")) return svg;
  const open = /<svg\b(?:"[^"]*"|'[^']*'|[^>"'])*>/i.exec(svg);
  if (!open || open[0].endsWith("/>")) return svg;
  const at = open.index + open[0].length;
  const style = `<style>:root{${vars.map(([name, value]) => `${name}:${value};`).join("")}}</style>`;
  return svg.slice(0, at) + style + svg.slice(at);
}

export function svgDataUrl(svg: string): string {
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

// ---- Render cache ----

export interface RenderedPage {
  html: string;
  built: boolean;
}

const rendered = new Map<string, Promise<RenderedPage>>();
const renderedSync = new Map<string, string>();

/** Synchronous cache read so remounting a preview never flashes or races an empty `srcDoc=""`. */
export function peekRenderedHtml(prismId: string, version: number): string | null {
  return renderedSync.get(`${prismId}:${version}`) ?? null;
}

/** Drops a page, so that the next look asks the server to build it again. */
export function forgetRenderedHtml(prismId: string, version: number): void {
  rendered.delete(`${prismId}:${version}`);
  renderedSync.delete(`${prismId}:${version}`);
}

/** The build failed: the page the server sent explains why and is not the Prism. */
export class BuildFailedError extends Error {
  override name = "BuildFailedError";
}

/**
 * Compiled HTML per immutable `prismId:version` with build status. A failed build still returns its
 * diagnostic page to show, but is never cached, so the next look asks the server again.
 */
export function loadRenderedPage(
  api: RantaiApi,
  prismId: string,
  version: number,
): Promise<RenderedPage> {
  const key = `${prismId}:${version}`;
  let hit = rendered.get(key);
  if (!hit) {
    hit = api.renderPrismPage(prismId, version).then((page) => {
      if (page.built) renderedSync.set(key, page.html);
      else rendered.delete(key);
      return page;
    });
    rendered.set(key, hit);
    hit.catch(() => {
      rendered.delete(key);
      renderedSync.delete(key);
    });
  }
  return hit;
}

/**
 * Compiled HTML per immutable `prismId:version`. A failed build still returns its diagnostic page
 * to show, but is never cached, so the next look asks the server again.
 */
export function loadRenderedHtml(api: RantaiApi, prismId: string, version: number) {
  return loadRenderedPage(api, prismId, version).then((page) => page.html);
}

/** The standalone page of a version that built; a diagnostic page is never a deliverable. */
export async function loadExportableHtml(
  api: RantaiApi,
  prismId: string,
  version: number,
): Promise<string> {
  const { html, built } = await api.renderPrismPage(prismId, version);
  if (!built) throw new BuildFailedError("This version did not build.");
  return html;
}
