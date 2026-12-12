import type { MeProfileDto } from "@rantai/api-client";
import type { IconName } from "@rantai/ui";

export interface NavItem {
  id: "search" | "projects" | "agents" | "prisms" | "tools" | "knowledge";
  label: string;
  icon: IconName;
}

/** The six primary destinations, in sidebar order. */
export const PRIMARY_NAV: readonly NavItem[] = [
  { id: "search", label: "Search", icon: "search" },
  { id: "projects", label: "Projects", icon: "projects" },
  { id: "agents", label: "Agents", icon: "bot" },
  { id: "prisms", label: "Prisms", icon: "prism" },
  { id: "tools", label: "Tools", icon: "plug" },
  { id: "knowledge", label: "Knowledge", icon: "doc" },
];

export interface RecentChat {
  id: string;
  title: string;
}

export const SAMPLE_RECENTS: readonly RecentChat[] = [
  { id: "r1", title: "Payment terms in vendor draft" },
  { id: "r2", title: "Q3 pricing page Prism" },
  { id: "r3", title: "Board review deck outline" },
  { id: "r4", title: "Sandbox deployment notes" },
  { id: "r5", title: "Acme NDA redline summary" },
];

export interface CurrentUser {
  name: string;
  email: string;
  plan: string;
  isAdmin: boolean;
  avatarUrl?: string | null;
}

export const SAMPLE_USER: CurrentUser = {
  name: "Shiro",
  email: "shiro@acme.co",
  plan: "Pro",
  isAdmin: true,
};

/** Shown while `/v1/me` loads; never presented as a real account. */
export const PENDING_USER: CurrentUser = { name: "", email: "", plan: "", isAdmin: false };

function titleCase(word: string): string {
  return word ? word.charAt(0).toUpperCase() + word.slice(1) : word;
}

/** Maps the caller's `/v1/me` profile onto the sidebar's account shape. */
export function userFromMe(me: MeProfileDto): CurrentUser {
  const name = me.displayName.trim() || me.nickname.trim() || me.email.split("@")[0] || me.email;
  return {
    name,
    email: me.email,
    plan: titleCase(me.planTier.trim()),
    isAdmin: me.isAdmin,
    avatarUrl: me.avatarUrl ?? null,
  };
}

export type ChatMode = "auto" | "just-chat" | "knowledge-chat";

/** Auto in the agent picker: the server picks the agent for each turn. */
export const AUTO_MODE = { label: "Auto", hint: "Picks the best agent for each message" } as const;

export interface ModelOption {
  id: string;
  label: string;
  hint: string;
  /** Built-in default chat modes that are always available in every workspace. */
  defaultMode?: boolean;
}

/** The 2 built-in default chat modes always available in the Mode / Agent selector. */
export const DEFAULT_CHAT_MODELS: readonly (ModelOption & { id: ChatMode })[] = [
  {
    id: "just-chat",
    label: "Just Chat",
    hint: "Fast direct conversation · no KB lookup",
    defaultMode: true,
  },
  {
    id: "knowledge-chat",
    label: "Knowledge Chat",
    hint: "Grounded answers with citations from your Knowledge Bases",
    defaultMode: true,
  },
];

/** Underlying LLM models selectable per turn in ModelPicker (independent of Chat Mode / Agent). */
export const MODEL_OPTIONS: readonly ModelOption[] = [
  { id: "nano", label: "RantAI Nano", hint: "Everyday fast · Hy4 Flash" },
  { id: "swift", label: "RantAI Swift", hint: "Balanced reasoning · DeepSeek-V4.1 Flash" },
  { id: "prime", label: "RantAI Prime", hint: "Flagship multimodal · Hy4" },
  { id: "mimo-v2.6-pro", label: "MiMo-V2.6 Pro", hint: "Omni-modal flagship · 1M context" },
  { id: "kimi-k3.1-pro", label: "Kimi K3.1 Pro", hint: "Frontier reasoning & coding · 1M context" },
  { id: "glm-5.3", label: "GLM-5.3", hint: "Deep reasoning & agent workflows" },
  { id: "glm-5.3-flash", label: "GLM-5.3 Flash", hint: "Fast multimodal reasoning" },
  { id: "minimax-m3.1-flash", label: "MiniMax-M3.1 Flash", hint: "Fast multimodal · 512K output" },
  { id: "minimax-m3", label: "MiniMax-M3", hint: "Native multimodal · 1M output" },
];

/** The model a new chat or agent starts on; the server's default (`RANTAI_LLM_DEFAULT_MODEL`) is the same Hy4 Flash. */
export const DEFAULT_MODEL_ID = "nano";

/** Chats and agents saved before the Auto option was removed store "auto", which the server always resolved to the default model. */
export function normalizeModelId(id: string | null | undefined): string {
  return !id || id === "auto" ? DEFAULT_MODEL_ID : id;
}

/** MODEL_OPTIONS shaped for `SelectMenu` (agent model fields). */
export const MODEL_MENU_OPTIONS = MODEL_OPTIONS.map((m) => ({
  value: m.id,
  label: m.label,
  hint: m.hint,
}));

export function isDefaultMode(id: string): id is ChatMode {
  return DEFAULT_CHAT_MODELS.some((m) => m.id === id);
}

/** Returns Just Chat and Knowledge Chat ahead of any extra mode options. */
export function withDefaultModes(options: readonly ModelOption[]): readonly ModelOption[] {
  return [...DEFAULT_CHAT_MODELS, ...options.filter((o) => !isDefaultMode(o.id))];
}
