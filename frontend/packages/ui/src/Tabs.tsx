import { type KeyboardEvent, type ReactNode, useId, useRef } from "react";
import { cx } from "./cx";

export interface TabItem<T extends string> {
  id: T;
  label: string;
  /** Small trailing count, e.g. pending approvals. */
  count?: number;
}

export interface TabsProps<T extends string> {
  /** Accessible name of the tab list. */
  label: string;
  items: ReadonlyArray<TabItem<T>>;
  value: T;
  onChange: (value: T) => void;
  /** Content of the selected tab, rendered inside its `tabpanel`. */
  children?: ReactNode;
  className?: string;
}

/** Index the roving focus moves to for a key, or `null` when the key is not a tab key. */
export function nextTabIndex(current: number, key: string, count: number): number | null {
  if (count <= 0) return null;
  switch (key) {
    case "ArrowRight":
      return (current + 1) % count;
    case "ArrowLeft":
      return (current - 1 + count) % count;
    case "Home":
      return 0;
    case "End":
      return count - 1;
    default:
      return null;
  }
}

/**
 * WAI-ARIA tabs with automatic activation: one tab stop, arrows/Home/End move and select.
 * For switching views; filters that narrow one list use `Segmented`.
 */
export function Tabs<T extends string>({
  label,
  items,
  value,
  onChange,
  children,
  className,
}: TabsProps<T>) {
  const base = useId();
  const refs = useRef<Array<HTMLButtonElement | null>>([]);
  const tabId = (id: T) => `${base}-tab-${id}`;
  const panelId = (id: T) => `${base}-panel-${id}`;
  const selected = Math.max(
    0,
    items.findIndex((t) => t.id === value),
  );

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const next = nextTabIndex(selected, event.key, items.length);
    const item = next === null ? undefined : items[next];
    if (next === null || !item) return;
    event.preventDefault();
    onChange(item.id);
    refs.current[next]?.focus();
  };

  return (
    <div className={cx("rai-tabs", className)}>
      <div className="rai-tabs__list" role="tablist" aria-label={label} onKeyDown={onKeyDown}>
        {items.map((t, i) => {
          const on = i === selected;
          return (
            <button
              key={t.id}
              ref={(el) => {
                refs.current[i] = el;
              }}
              type="button"
              role="tab"
              id={tabId(t.id)}
              aria-selected={on}
              aria-controls={panelId(t.id)}
              tabIndex={on ? 0 : -1}
              className="rai-tabs__tab"
              onClick={() => onChange(t.id)}
            >
              {t.label}
              {t.count ? <span className="rai-tabs__count">{t.count}</span> : null}
            </button>
          );
        })}
      </div>
      {items[selected] ? (
        <div
          className="rai-tabs__panel"
          role="tabpanel"
          id={panelId(items[selected].id)}
          aria-labelledby={tabId(items[selected].id)}
        >
          {children}
        </div>
      ) : null}
    </div>
  );
}
