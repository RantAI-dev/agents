import { Icon } from "@rantai/ui";
import { Link } from "@tanstack/react-router";
import { useEffect, useRef, useState } from "react";
import type { CurrentUser } from "./data";

export interface UserMenuProps {
  user: CurrentUser;
  collapsed: boolean;
  onOpenSettings: () => void;
  /** Ends the server session; the link still navigates to sign-in either way. */
  onSignOut?: () => void;
}

export function UserMenu({ user, collapsed, onOpenSettings, onSignOut }: UserMenuProps) {
  const [open, setOpen] = useState(false);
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

  const initial = user.name.slice(0, 1).toUpperCase();
  return (
    <div className="user-menu" ref={rootRef}>
      {open ? (
        <div className="user-pop" role="menu" aria-label="Account menu">
          <div className="user-pop__email">{user.email}</div>
          <button
            type="button"
            role="menuitem"
            className="user-pop__item"
            onClick={() => {
              setOpen(false);
              onOpenSettings();
            }}
          >
            <Icon name="settings" size={17} />
            <span>Settings</span>
          </button>
          {user.isAdmin ? (
            <Link to="/admin" role="menuitem" className="user-pop__item">
              <Icon name="shield" size={17} />
              <span>Admin console</span>
            </Link>
          ) : null}
          <div className="user-pop__sep" />
          <Link to="/login" role="menuitem" className="user-pop__item" onClick={onSignOut}>
            <Icon name="logout" size={17} />
            <span>Sign out</span>
          </Link>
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
              <span>· {user.plan}</span>
            </span>
            <Icon name="chevron-down" size={15} className="user-trigger__chev" />
          </>
        )}
      </button>
    </div>
  );
}
