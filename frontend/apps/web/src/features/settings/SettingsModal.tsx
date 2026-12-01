import { Icon, Modal, cx } from "@rantai/ui";
import { type KeyboardEvent, useEffect, useRef, useState } from "react";
import { type Edition, type RantaiApi, api as liveApi } from "../../lib/api";
import type { CurrentUser } from "../workspace/data";
import { AccountPane } from "./panes/AccountPane";
import { AppearancePane } from "./panes/AppearancePane";
import { BillingPane } from "./panes/BillingPane";
import {
  CapabilitiesPane,
  NotificationsPane,
  PersonalizationPane,
  PrivacyPane,
} from "./panes/PreferencePanes";
import { UsagePane } from "./panes/UsagePane";
import { syncSettingsParam } from "./settingsUrl";
import { SETTINGS_TABS, type SettingsTabId, filterTabs, tabAfterKey } from "./tabs";

export interface SettingsModalProps {
  open: boolean;
  onClose: () => void;
  tab: SettingsTabId;
  onTabChange: (tab: SettingsTabId) => void;
  user: CurrentUser;
  edition: Edition | null;
  api?: RantaiApi;
  /** Opens Memory Studio directly inside Personalization when triggered from Project Workspace. */
  initialMemoryOpen?: boolean;
}

function Pane({
  tab,
  user,
  edition,
  api,
  initialMemoryOpen,
}: {
  tab: SettingsTabId;
  user: CurrentUser;
  edition: Edition | null;
  api: RantaiApi;
  initialMemoryOpen: boolean;
}) {
  switch (tab) {
    case "account":
      return <AccountPane api={api} user={user} />;
    case "billing":
      return <BillingPane edition={edition} api={api} />;
    case "usage":
      return <UsagePane api={api} edition={edition} />;
    case "appearance":
      return <AppearancePane api={api} />;
    case "personalization":
      return <PersonalizationPane api={api} initialMemoryOpen={initialMemoryOpen} />;
    case "capabilities":
      return <CapabilitiesPane api={api} />;
    case "notifications":
      return <NotificationsPane api={api} />;
    case "privacy":
      return <PrivacyPane api={api} />;
  }
}

export function SettingsModal({
  open,
  onClose,
  tab,
  onTabChange,
  user,
  edition,
  api = liveApi,
  initialMemoryOpen = false,
}: SettingsModalProps) {
  const [query, setQuery] = useState("");
  const railRef = useRef<HTMLDivElement>(null);
  const visible = filterTabs(query);
  const active = SETTINGS_TABS.find((t) => t.id === tab);
  const activeVisible = visible.some((t) => t.id === tab);
  const focusableTabId = activeVisible ? tab : (visible[0]?.id ?? null);

  useEffect(() => {
    if (!open) setQuery("");
    syncSettingsParam(open, tab, initialMemoryOpen);
  }, [open, tab, initialMemoryOpen]);

  const onRailKey = (event: KeyboardEvent<HTMLDivElement>) => {
    const next = tabAfterKey(tab, event.key, visible);
    if (!next) return;
    event.preventDefault();
    onTabChange(next);
    railRef.current?.querySelector<HTMLButtonElement>(`[data-tab="${next}"]`)?.focus();
  };

  return (
    <Modal open={open} onClose={onClose} title="Settings" size="lg" className="settings">
      <aside className="s-rail" aria-label="Settings sections">
        <label className="s-search">
          <Icon name="search" size={15} />
          <input
            placeholder="Search"
            aria-label="Search settings"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "ArrowDown" && visible[0]) {
                event.preventDefault();
                railRef.current
                  ?.querySelector<HTMLButtonElement>(`[data-tab="${visible[0].id}"]`)
                  ?.focus();
              }
            }}
          />
        </label>
        <div
          ref={railRef}
          className="s-rail__tabs"
          role="tablist"
          aria-orientation="vertical"
          aria-label="Settings"
          onKeyDown={onRailKey}
        >
          {visible.map((t) => (
            <button
              key={t.id}
              type="button"
              role="tab"
              id={`settings-tab-${t.id}`}
              data-tab={t.id}
              aria-selected={t.id === tab}
              aria-controls="settings-panel"
              tabIndex={t.id === focusableTabId ? 0 : -1}
              className={cx("s-tab", t.groupStart && !query && "s-tab--group")}
              onClick={() => onTabChange(t.id)}
            >
              <Icon name={t.icon} size={17} />
              <span>{t.label}</span>
            </button>
          ))}
          {visible.length === 0 ? <p className="s-rail__none">No matching settings</p> : null}
        </div>
      </aside>
      <div
        className="s-content"
        id="settings-panel"
        role="tabpanel"
        aria-labelledby={activeVisible ? `settings-tab-${tab}` : "settings-panel-heading"}
      >
        <h2 className="s-content__title" id="settings-panel-heading">
          {active?.label}
        </h2>
        <div className="s-pane">
          <Pane
            tab={tab}
            user={user}
            edition={edition}
            api={api}
            initialMemoryOpen={initialMemoryOpen}
          />
        </div>
      </div>
    </Modal>
  );
}
