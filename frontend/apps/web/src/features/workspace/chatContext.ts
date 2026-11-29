import type { DesignSystemDto, KbDto, McpServerDto, PrismDto } from "@rantai/api-client";
import { useCallback, useEffect, useRef, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { settle } from "../../lib/resource";

/** Everything the `+` menu and the Add context modal can attach, loaded once per composer. */
export interface ContextCatalog {
  kbs: KbDto[];
  designSystems: DesignSystemDto[];
  mcpServers: McpServerDto[];
  prisms: PrismDto[];
}

export const EMPTY_CATALOG: ContextCatalog = {
  kbs: [],
  designSystems: [],
  mcpServers: [],
  prisms: [],
};

/** One page of each source; a failing source is just empty so the others still show. */
export async function loadCatalog(api: RantaiApi): Promise<ContextCatalog> {
  const [kbs, designSystems, mcpServers, prisms] = await Promise.all([
    settle(() => api.listKbs()),
    settle(() => api.listDesignSystems()),
    settle(() => api.listMcpServers()),
    settle(() => api.listPrisms()),
  ]);
  return {
    kbs: kbs.kind === "ready" ? kbs.data.data : [],
    designSystems: designSystems.kind === "ready" ? designSystems.data.data : [],
    mcpServers: mcpServers.kind === "ready" ? mcpServers.data.data : [],
    prisms: prisms.kind === "ready" ? prisms.data.data : [],
  };
}

/** Loads the catalog the first time `wanted` turns true, so the home page fetches nothing extra. */
export function useCatalog(
  api: RantaiApi | undefined,
  wanted: boolean,
): { catalog: ContextCatalog; loading: boolean } {
  const [catalog, setCatalog] = useState<ContextCatalog | null>(null);
  const started = useRef(false);
  useEffect(() => {
    if (!api || !wanted || started.current) return;
    started.current = true;
    let live = true;
    void loadCatalog(api).then((next) => {
      if (live) setCatalog(next);
    });
    return () => {
      live = false;
      started.current = false;
    };
  }, [api, wanted]);
  return { catalog: catalog ?? EMPTY_CATALOG, loading: api !== undefined && catalog === null };
}

/** A picked design system; only the name is needed for its chip. */
export interface DesignPick {
  id: string;
  name: string;
}

/** A prism attached as context, kept with its title and kind for the chip. */
export interface PrismPick {
  id: string;
  title: string;
  kind: string;
}

/** Per-chat context that outlives one turn: design system, tools and memory. */
export interface ChatContextState {
  designSystem: DesignPick | null;
  toolIds: string[];
  useMemory: boolean;
}

export const INITIAL_CHAT_CONTEXT: ChatContextState = {
  designSystem: null,
  toolIds: [],
  useMemory: true,
};

export function toggleId(list: readonly string[], id: string): string[] {
  return list.includes(id) ? list.filter((x) => x !== id) : [...list, id];
}

/** State for the per-chat context, with a reset used whenever a fresh chat starts. */
export function useChatContext() {
  const [state, setState] = useState<ChatContextState>(INITIAL_CHAT_CONTEXT);
  const reset = useCallback(() => setState(INITIAL_CHAT_CONTEXT), []);
  return {
    ...state,
    reset,
    setDesignSystem: (designSystem: DesignPick | null) => setState((s) => ({ ...s, designSystem })),
    toggleTool: (id: string) => setState((s) => ({ ...s, toolIds: toggleId(s.toolIds, id) })),
    clearTools: () => setState((s) => ({ ...s, toolIds: [] })),
    setUseMemory: (useMemory: boolean) => setState((s) => ({ ...s, useMemory })),
  };
}

export type ChatContextControls = ReturnType<typeof useChatContext>;

/** Short uppercase kind label for a prism row or chip. */
export function prismKindLabel(kind: string): string {
  const labels: Record<string, string> = {
    html: "HTML",
    deck: "Deck",
    svg: "SVG",
    mermaid: "Mermaid",
    markdown: "Markdown",
    react: "React",
    code: "Code",
  };
  return labels[kind] ?? kind;
}

/** Compact relative stamp for list rows: `14:05`, `Nov 27`, or `2025-03-02`. */
export function shortStamp(iso: string, now: Date = new Date()): string {
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return "";
  const pad = (n: number) => String(n).padStart(2, "0");
  if (at.toDateString() === now.toDateString())
    return `${pad(at.getHours())}:${pad(at.getMinutes())}`;
  if (at.getFullYear() === now.getFullYear()) {
    return at.toLocaleDateString("en-US", { month: "short", day: "numeric" });
  }
  return `${at.getFullYear()}-${pad(at.getMonth() + 1)}-${pad(at.getDate())}`;
}
