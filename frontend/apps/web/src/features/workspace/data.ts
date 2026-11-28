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
}

export const SAMPLE_USER: CurrentUser = {
  name: "Shiro",
  email: "shiro@acme.co",
  plan: "Pro",
  isAdmin: true,
};

export interface ModelOption {
  id: string;
  label: string;
  hint: string;
}

export const MODEL_OPTIONS: readonly ModelOption[] = [
  { id: "auto", label: "Auto", hint: "Picks the right model for each message" },
  { id: "fast", label: "RantAI Fast", hint: "Quick everyday answers (Hy4 Flash)" },
  { id: "prime", label: "RantAI Prime", hint: "Deeper reasoning (DeepSeek-V4 Pro)" },
  { id: "hy4-flash", label: "Hy4 Flash", hint: "Tencent TokenHub · fast multimodal" },
  { id: "glm-5.3-flash", label: "GLM-5.3 Flash", hint: "Tencent TokenHub · reasoning flash" },
  { id: "minimax-m3.1-flash", label: "MiniMax M3.1 Flash", hint: "Tencent TokenHub · lightweight" },
  {
    id: "deepseek-v4-pro",
    label: "DeepSeek-V4 Pro",
    hint: "Tencent TokenHub · frontier reasoning",
  },
  { id: "kimi-k3.1-pro", label: "Kimi K3.1 Pro", hint: "Tencent TokenHub · long-context pro" },
];
