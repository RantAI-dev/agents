import { Icon, Modal, cx } from "@rantai/ui";
import { type KeyboardEvent, useRef, useState } from "react";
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
import { API_KEYS_URL, SETTINGS_TABS, type SettingsTabId, filterTabs, tabAfterKey } from "./tabs";

export interface SettingsModalProps {
  open: boolean;
  onClose: () => void;
  tab: SettingsTabId;
  onTabChange: (tab: SettingsTabId) => void;
  user: CurrentUser;
  edition: Edition | null;
  api?: RantaiApi;
}

function Pane({
  tab,
  user,
  edition,
  api,
}: { tab: SettingsTabId; user: CurrentUser; edition: Edition | null; api: RantaiApi }) {
  switch (tab) {
    case "account":
      return <AccountPane user={user} />;
    case "billing":
      return <BillingPane edition={edition} api={api} />;
    case "usage":
      return <UsagePane api={api} />;
    case "appearance":
      return <AppearancePane />;
    case "personalization":
      return <PersonalizationPane api={api} />;
    case "capabilities":
      return <CapabilitiesPane />;
    case "notifications":
      return <NotificationsPane />;
    case "privacy":
      return <PrivacyPane />;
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
}: SettingsModalProps) {
  const [query, setQuery] = useState("");
  const railRef = useRef<HTMLDivElement>(null);
  const visible = filterTabs(query);
  const active = SETTINGS_TABS.find((t) => t.id === tab);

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
              tabIndex={t.id === tab ? 0 : -1}
              className={cx("s-tab", t.groupStart && !query && "s-tab--group")}
              onClick={() => onTabChange(t.id)}
            >
              <Icon name={t.icon} size={17} />
              <span>{t.label}</span>
            </button>
          ))}
          {visible.length === 0 ? <p className="s-rail__none">No matching settings</p> : null}
        </div>
        <a className="s-tab s-rail__foot" href={API_KEYS_URL} target="_blank" rel="noreferrer">
          <Icon name="key" size={17} />
          <span>API keys</span>
          <Icon name="external" size={14} className="s-tab__tail" />
          <span className="sr-only">(opens in a new tab)</span>
        </a>
      </aside>
      <div
        className="s-content"
        id="settings-panel"
        role="tabpanel"
        aria-labelledby={`settings-tab-${tab}`}
      >
        <h2 className="s-content__title">{active?.label}</h2>
        <div className="s-pane">
          <Pane tab={tab} user={user} edition={edition} api={api} />
        </div>
      </div>
    </Modal>
  );
}
