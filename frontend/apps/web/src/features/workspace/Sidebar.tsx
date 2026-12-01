import { Icon, cx } from "@rantai/ui";
import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { BrandMark } from "./BrandMark";
import { RecentRow } from "./RecentRow";
import { UserMenu } from "./UserMenu";
import { type CurrentUser, type NavItem, PRIMARY_NAV, type RecentChat } from "./data";

export interface SidebarProps {
  user: CurrentUser;
  recents: readonly RecentChat[];
  collapsed: boolean;
  onToggleCollapsed: () => void;
  activeNav: NavItem["id"] | null;
  hiddenNavIds?: ReadonlySet<NavItem["id"]>;
  onNavigate: (id: NavItem["id"]) => void;
  onNewChat: () => void;
  onOpenSettings: () => void;
  onOpenBilling?: () => void;
  onOpenUsage?: () => void;
  creditsRemaining?: number | null;
  onOpenRecent?: (id: string) => void;
  activeChatId?: string | null;
  onSignOut?: () => void;
  onRenameChat?: (id: string, title: string) => Promise<void> | void;
  onDeleteChat?: (id: string) => Promise<void> | void;
}

export function Sidebar({
  user,
  recents,
  collapsed,
  onToggleCollapsed,
  activeNav,
  hiddenNavIds,
  onNavigate,
  onNewChat,
  onOpenSettings,
  onOpenBilling,
  onOpenUsage,
  creditsRemaining = null,
  onOpenRecent,
  activeChatId = null,
  onSignOut,
  onRenameChat,
  onDeleteChat,
}: SidebarProps) {
  const [recentsOpen, setRecentsOpen] = useState(true);
  const [filterOpen, setFilterOpen] = useState(false);
  const [recentQuery, setRecentQuery] = useState("");
  const needle = recentQuery.trim().toLowerCase();
  const visibleRecents = needle
    ? recents.filter((c) => c.title.toLowerCase().includes(needle))
    : recents;
  return (
    <nav className={cx("side", collapsed && "side--collapsed")} aria-label="Workspace">
      <div className="side__top">
        <button
          type="button"
          className="side__icon-btn"
          aria-label={collapsed ? "Expand sidebar" : "Collapse sidebar"}
          aria-expanded={!collapsed}
          onClick={onToggleCollapsed}
        >
          <Icon name="sidebar" size={19} />
        </button>
        {collapsed ? null : (
          <Link to="/" className="side__brand">
            <BrandMark />
            <span>Agents</span>
          </Link>
        )}
      </div>

      <button
        type="button"
        className="side__new"
        onClick={onNewChat}
        aria-label={collapsed ? "New chat" : undefined}
      >
        <Icon name="plus" size={19} />
        {collapsed ? null : <span>New</span>}
      </button>

      <div className="side__grow">
        <ul className="side__nav">
          {PRIMARY_NAV.filter((item) => !hiddenNavIds?.has(item.id)).map((item) => (
            <li key={item.id}>
              <button
                type="button"
                className="side__nav-item"
                aria-current={activeNav === item.id ? "page" : undefined}
                aria-label={collapsed ? item.label : undefined}
                title={collapsed ? item.label : undefined}
                onClick={() => onNavigate(item.id)}
              >
                <Icon name={item.icon} size={19} />
                {collapsed ? null : <span>{item.label}</span>}
              </button>
            </li>
          ))}
        </ul>

        {collapsed ? null : (
          <section className="side__recents" aria-label="Recent chats">
            <div className="side__recents-head">
              <button
                type="button"
                className={cx("side__recents-toggle", !recentsOpen && "is-collapsed")}
                aria-expanded={recentsOpen}
                onClick={() => setRecentsOpen((v) => !v)}
              >
                <span>Recents</span>
                <Icon name="chevron-down" size={13} />
              </button>
              <button
                type="button"
                className="side__filter-btn"
                aria-label="Filter recent chats"
                aria-pressed={filterOpen}
                onClick={() => {
                  setFilterOpen((v) => !v);
                  if (filterOpen) setRecentQuery("");
                }}
              >
                <Icon name="search" size={13} />
              </button>
            </div>
            {recentsOpen && filterOpen ? (
              <input
                type="search"
                className="side__filter-input"
                aria-label="Filter recent chats"
                placeholder="Filter chats…"
                value={recentQuery}
                onChange={(event) => setRecentQuery(event.target.value)}
              />
            ) : null}
            {recentsOpen ? (
              <ul className="side__recents-list">
                {visibleRecents.length === 0 ? (
                  <li className="side__recents-none">
                    {needle ? "No matching chats" : "No chats yet"}
                  </li>
                ) : null}
                {visibleRecents.map((chat) => (
                  <RecentRow
                    key={chat.id}
                    chat={chat}
                    active={activeChatId === chat.id}
                    onOpen={onOpenRecent}
                    onRename={onRenameChat}
                    onDelete={onDeleteChat}
                  />
                ))}
              </ul>
            ) : null}
          </section>
        )}
      </div>

      <div className="side__foot">
        {!collapsed && creditsRemaining !== null ? (
          <button
            type="button"
            className="side-credits"
            onClick={onOpenBilling ?? onOpenSettings}
            aria-label="Credits and billing"
          >
            <span className="side-credits__label">Frontier credits</span>
            <span className="side-credits__val">{creditsRemaining.toLocaleString()}</span>
          </button>
        ) : null}
        <UserMenu
          user={user}
          collapsed={collapsed}
          onOpenSettings={onOpenSettings}
          {...(onOpenUsage ? { onOpenUsage } : {})}
          {...(onOpenBilling ? { onOpenPlans: onOpenBilling } : {})}
          {...(onSignOut ? { onSignOut } : {})}
        />
        {collapsed ? null : (
          <button
            type="button"
            className="side__foot-btn"
            aria-label="Settings"
            title="Settings"
            onClick={onOpenSettings}
          >
            <Icon name="settings" size={17} />
          </button>
        )}
      </div>
    </nav>
  );
}
