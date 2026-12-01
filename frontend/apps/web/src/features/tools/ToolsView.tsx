import { cx } from "@rantai/ui";
import { useCallback, useEffect, useState } from "react";
import { type OwnershipScope, OwnershipTabs } from "../../components/OwnershipTabs";
import type { RantaiApi } from "../../lib/api";
import { useResource } from "../../lib/resource";
import { ApprovalsPanel } from "./ApprovalsPanel";
import { McpServersPanel } from "./McpServersPanel";
import { PipelinesPanel } from "./PipelinesPanel";

export const TOOLS_TABS = [
  { id: "servers", label: "MCP Servers" },
  { id: "approvals", label: "Approvals" },
  { id: "pipelines", label: "Pipelines" },
] as const;

export type ToolsTab = (typeof TOOLS_TABS)[number]["id"];

function readInitialTab(fallback: ToolsTab): ToolsTab {
  if (typeof window === "undefined") return fallback;
  const raw = new URLSearchParams(window.location.search).get("tab");
  if (raw === "servers" || raw === "approvals" || raw === "pipelines") return raw;
  return fallback;
}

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

/** Tools workspace: MCP servers, durable approvals inbox, and versioned pipelines. */
export function ToolsView({
  api,
  defaultTab = "servers",
  initialScope = "all",
}: { api: RantaiApi; defaultTab?: ToolsTab; initialScope?: OwnershipScope }) {
  const [tab, setTabState] = useState<ToolsTab>(() => readInitialTab(defaultTab));
  const [scope, setScope] = useState<OwnershipScope>(initialScope);

  const [serversRes, reloadServers] = useResource(() => api.listMcpServers(), api);
  const [requestsRes, reloadRequests] = useResource(() => api.listMcpRequests(), api);

  const pendingCount =
    requestsRes.kind === "ready"
      ? requestsRes.data.data.filter((r) => r.decision === "pending").length
      : 0;

  const setTab = useCallback((next: ToolsTab) => {
    setTabState(next);
    if (typeof window === "undefined") return;
    const params = new URLSearchParams(window.location.search);
    if (next === "servers") params.delete("tab");
    else params.set("tab", next);
    const qs = params.toString();
    const url = `${window.location.pathname}${qs ? `?${qs}` : ""}`;
    window.history.replaceState(null, "", url);
  }, []);

  useEffect(() => {
    if (typeof window === "undefined") return;
    const onPop = () => setTabState(readInitialTab(defaultTab));
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, [defaultTab]);

  return (
    <div className="tl-page">
      <header className="tl-page__head">
        <h1 className="tl-page__title">Tools</h1>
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
              <span>{t.label}</span>
              {t.id === "approvals" && pendingCount > 0 ? (
                <span className="tl-tab__count" aria-label={`${pendingCount} pending`}>
                  {pendingCount}
                </span>
              ) : null}
            </button>
          ))}
        </div>
      </header>

      {tab !== "approvals" ? (
        <div className="own-bar">
          <OwnershipTabs value={scope} onChange={setScope} ariaLabel="Filter tools by ownership" />
        </div>
      ) : null}

      <div role="tabpanel" id={`tools-panel-${tab}`} aria-labelledby={`tools-tab-${tab}`}>
        {tab === "servers" ? (
          <McpServersPanel
            api={api}
            ownershipScope={scope}
            sharedServers={serversRes}
            onServersChanged={reloadServers}
          />
        ) : null}
        {tab === "approvals" ? (
          <ApprovalsPanel
            api={api}
            {...(serversRes.kind === "ready" ? { sharedServers: serversRes.data.data } : {})}
            sharedRequests={requestsRes}
            onRequestsChanged={reloadRequests}
          />
        ) : null}
        {tab === "pipelines" ? (
          <PipelinesPanel
            api={api}
            ownershipScope={scope}
            {...(serversRes.kind === "ready" ? { sharedServers: serversRes.data.data } : {})}
          />
        ) : null}
      </div>
    </div>
  );
}
