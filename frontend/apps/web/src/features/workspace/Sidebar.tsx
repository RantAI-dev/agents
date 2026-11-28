import { Icon, cx } from "@rantai/ui";
import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { BrandMark } from "./BrandMark";
import { UserMenu } from "./UserMenu";
import { type CurrentUser, type NavItem, PRIMARY_NAV, type RecentChat } from "./data";

export interface SidebarProps {
  user: CurrentUser;
  recents: readonly RecentChat[];
  collapsed: boolean;
  onToggleCollapsed: () => void;
  activeNav: NavItem["id"] | null;
  onNavigate: (id: NavItem["id"]) => void;
  onNewChat: () => void;
  onOpenSettings: () => void;
  onOpenRecent?: (id: string) => void;
  activeChatId?: string | null;
  onSignOut?: () => void;
}

export function Sidebar({
  user,
  recents,
  collapsed,
  onToggleCollapsed,
  activeNav,
  onNavigate,
  onNewChat,
  onOpenSettings,
  onOpenRecent,
  activeChatId = null,
  onSignOut,
}: SidebarProps) {
  const [recentsOpen, setRecentsOpen] = useState(true);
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
            <span>RantAI</span>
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
        {collapsed ? null : <span>New chat</span>}
      </button>

      <div className="side__grow">
        <ul className="side__nav">
          {PRIMARY_NAV.map((item) => (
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
            <button
              type="button"
              className={cx("side__recents-toggle", !recentsOpen && "is-collapsed")}
              aria-expanded={recentsOpen}
              onClick={() => setRecentsOpen((v) => !v)}
            >
              <span>Recents</span>
              <Icon name="chevron-down" size={13} />
            </button>
            {recentsOpen ? (
              <ul className="side__recents-list">
                {recents.length === 0 ? <li className="side__recents-none">No chats yet</li> : null}
                {recents.map((chat) => (
                  <li key={chat.id}>
                    <button
                      type="button"
                      className="side__recent"
                      aria-current={activeChatId === chat.id ? "page" : undefined}
                      onClick={() => onOpenRecent?.(chat.id)}
                    >
                      <span>{chat.title}</span>
                    </button>
                  </li>
                ))}
              </ul>
            ) : null}
          </section>
        )}
      </div>

      <div className="side__foot">
        <UserMenu
          user={user}
          collapsed={collapsed}
          onOpenSettings={onOpenSettings}
          {...(onSignOut ? { onSignOut } : {})}
        />
      </div>
    </nav>
  );
}
