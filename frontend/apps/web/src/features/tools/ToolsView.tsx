import { cx } from "@rantai/ui";
import { useState } from "react";
import { type OwnershipScope, OwnershipTabs } from "../../components/OwnershipTabs";
import type { RantaiApi } from "../../lib/api";
import "../../styles/tools.css";
import { ApprovalsPanel } from "./ApprovalsPanel";
import { McpServersPanel } from "./McpServersPanel";
import { PipelinesPanel } from "./PipelinesPanel";

export const TOOLS_TABS = [
  { id: "servers", label: "MCP Servers" },
  { id: "approvals", label: "Approvals" },
  { id: "pipelines", label: "Pipelines" },
] as const;

export type ToolsTab = (typeof TOOLS_TABS)[number]["id"];

export function tabAfter(current: ToolsTab, key: string): ToolsTab | null {
  const at = TOOLS_TABS.findIndex((t) => t.id === current);
  const last = TOOLS_TABS.length - 1;
  const to =
    key === "ArrowRight"
      ? (at + 1) % TOOLS_TABS.length
      : key === "ArrowLeft"
        ? (at + last) % TOOLS_TABS.length
        : key === "Home"
          ? 0
          : key === "End"
            ? last
            : -1;
  return TOOLS_TABS[to]?.id ?? null;
}

/** Tools: MCP servers and pinned tools, single-use approvals, and agent pipelines. */
export function ToolsView({
  api,
  defaultTab = "servers",
  initialScope = "all",
}: { api: RantaiApi; defaultTab?: ToolsTab; initialScope?: OwnershipScope }) {
  const [tab, setTab] = useState<ToolsTab>(defaultTab);
  const [scope, setScope] = useState<OwnershipScope>(initialScope);
  return (
    <div className="tl-page">
      <header className="tl-page__head">
        <h1 className="tl-page__title">Tools</h1>
      </header>
      <div className="own-bar">
        <OwnershipTabs value={scope} onChange={setScope} ariaLabel="Filter tools by ownership" />
      </div>
      <div className="tl-tabs" role="tablist" aria-label="Tools sections">
        {TOOLS_TABS.map((t) => (
          <button
            key={t.id}
            type="button"
            role="tab"
            id={`tools-tab-${t.id}`}
            aria-selected={tab === t.id}
            aria-controls={`tools-panel-${t.id}`}
            tabIndex={tab === t.id ? 0 : -1}
            className={cx("tl-tab", tab === t.id && "is-selected")}
            onClick={() => setTab(t.id)}
            onKeyDown={(event) => {
              const next = tabAfter(tab, event.key);
              if (!next) return;
              event.preventDefault();
              setTab(next);
              document.getElementById(`tools-tab-${next}`)?.focus();
            }}
          >
            {t.label}
          </button>
        ))}
      </div>
      <div role="tabpanel" id={`tools-panel-${tab}`} aria-labelledby={`tools-tab-${tab}`}>
        {tab === "servers" ? <McpServersPanel api={api} ownershipScope={scope} /> : null}
        {tab === "approvals" ? <ApprovalsPanel api={api} /> : null}
        {tab === "pipelines" ? <PipelinesPanel api={api} ownershipScope={scope} /> : null}
      </div>
    </div>
  );
}
