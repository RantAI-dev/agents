import { nextTabIndex } from "@rantai/ui";
import { type KeyboardEvent, useRef, useSyncExternalStore } from "react";

export type TalkView = "build" | "test" | "draft";

const LABELS: Record<TalkView, string> = { build: "Build", test: "Test", draft: "Draft" };
// Matches the one-column breakpoint in agentWork.css.
const ONE_COLUMN = "(max-width: 1000px)";

/** True when there is room for the conversation or the draft, not both. */
export function useOneColumn(): boolean {
  return useSyncExternalStore(
    (changed) => {
      const query = window.matchMedia(ONE_COLUMN);
      query.addEventListener("change", changed);
      return () => query.removeEventListener("change", changed);
    },
    () => window.matchMedia(ONE_COLUMN).matches,
    () => false,
  );
}

/** Build and Test, and the draft too where it has no column of its own. Arrows move between them. */
export function TalkTabs({
  view,
  withDraft,
  onChange,
}: {
  view: TalkView;
  withDraft: boolean;
  onChange: (view: TalkView) => void;
}) {
  const list = useRef<HTMLDivElement>(null);
  const views: TalkView[] = withDraft ? ["build", "test", "draft"] : ["build", "test"];
  const onKeyDown = (event: KeyboardEvent) => {
    const next = nextTabIndex(views.indexOf(view), event.key, views.length);
    const to = next === null ? undefined : views[next];
    if (!to) return;
    event.preventDefault();
    onChange(to);
    list.current?.querySelector<HTMLElement>(`#ag-talk-${to}`)?.focus();
  };
  return (
    <div
      className="ag-talk__tabs"
      role="tablist"
      aria-label="Agent"
      ref={list}
      onKeyDown={onKeyDown}
    >
      {views.map((id) => (
        <button
          key={id}
          type="button"
          role="tab"
          id={`ag-talk-${id}`}
          aria-selected={view === id}
          aria-controls={`ag-talk-${id}-panel`}
          tabIndex={view === id ? 0 : -1}
          className="ag-talk__tab"
          onClick={() => onChange(id)}
        >
          {LABELS[id]}
        </button>
      ))}
    </div>
  );
}
