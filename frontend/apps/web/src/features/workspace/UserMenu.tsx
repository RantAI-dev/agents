import { Icon, type IconName } from "@rantai/ui";
import { Link } from "@tanstack/react-router";
import { useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import type { CurrentUser } from "./data";

export interface UserMenuProps {
  user: CurrentUser;
  collapsed: boolean;
  onOpenSettings: () => void;
  /** Settings → Usage; falls back to plain Settings. */
  onOpenUsage?: () => void;
  /** Settings → Billing ("View all plans"); falls back to plain Settings. */
  onOpenPlans?: () => void;
  /** Ends the server session and leaves for sign-in; without it the item is a plain link. */
  onSignOut?: () => void;
  /** Opens the menu on first render (tests, deep links). */
  defaultOpen?: boolean;
}

export function UserMenu({
  user,
  collapsed,
  onOpenSettings,
  onOpenUsage,
  onOpenPlans,
  onSignOut,
  defaultOpen = false,
}: UserMenuProps) {
  const [open, setOpen] = useState(defaultOpen);
  const rootRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onPointer = (event: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) setOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onPointer);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onPointer);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);

  const initial = (user.name || user.email).slice(0, 1).toUpperCase();
  const item = (key: string, icon: IconName, label: string, run: () => void): ReactNode => (
    <button
      key={key}
      type="button"
      role="menuitem"
      className="user-pop__item"
      onClick={() => {
        setOpen(false);
        run();
      }}
    >
      <Icon name={icon} size={17} />
      <span>{label}</span>
    </button>
  );
  return (
    <div className="user-menu" ref={rootRef}>
      {open ? (
        <div className="user-pop" role="menu" aria-label="Account menu">
          <div className="user-pop__email">{user.email}</div>
          {item("settings", "settings", "Settings", onOpenSettings)}
          {item("usage", "gauge", "Usage", onOpenUsage ?? onOpenSettings)}
          {user.isAdmin ? (
            <Link to="/admin" role="menuitem" className="user-pop__item">
              <Icon name="shield" size={17} />
              <span>Admin console</span>
            </Link>
          ) : null}
          <div className="user-pop__sep" />
          {item("plans", "card", "View all plans", onOpenPlans ?? onOpenSettings)}
          <div className="user-pop__sep" />
          {onSignOut ? (
            item("logout", "logout", "Log out", onSignOut)
          ) : (
            <Link to="/login" role="menuitem" className="user-pop__item">
              <Icon name="logout" size={17} />
              <span>Log out</span>
            </Link>
          )}
        </div>
      ) : null}
      <button
        type="button"
        className="user-trigger"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={collapsed ? `Account menu for ${user.name}` : undefined}
        onClick={() => setOpen((v) => !v)}
      >
        <span className="user-av" aria-hidden="true">
          {initial}
        </span>
        {collapsed ? null : (
          <>
            <span className="user-line">
              <b>{user.name}</b>
              {user.plan ? <span>· {user.plan}</span> : null}
            </span>
            <Icon name="chevron-down" size={15} className="user-trigger__chev" />
          </>
        )}
      </button>
    </div>
  );
}
