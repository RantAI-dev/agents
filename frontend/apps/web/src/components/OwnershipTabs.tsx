export type OwnershipScope = "all" | "yours" | "shared";

export const OWNERSHIP_SCOPES: ReadonlyArray<{ id: OwnershipScope; label: string }> = [
  { id: "all", label: "All" },
  { id: "yours", label: "Yours" },
  { id: "shared", label: "Shared with you" },
];

/** Filters a workspace resource list by ownership (`ownedByMe` defaults to true when omitted). */
export function filterByOwnership<T extends { ownedByMe?: boolean | undefined }>(
  items: readonly T[],
  scope: OwnershipScope,
): T[] {
  if (scope === "all") return [...items];
  if (scope === "yours") return items.filter((item) => item.ownedByMe !== false);
  return items.filter((item) => item.ownedByMe === false);
}

export interface OwnershipTabsProps {
  value: OwnershipScope;
  onChange: (scope: OwnershipScope) => void;
  ariaLabel?: string;
}

function nextOwnershipScope(current: OwnershipScope, key: string): OwnershipScope | null {
  const index = OWNERSHIP_SCOPES.findIndex((s) => s.id === current);
  const last = OWNERSHIP_SCOPES.length - 1;
  const target =
    key === "ArrowRight"
      ? (index + 1) % OWNERSHIP_SCOPES.length
      : key === "ArrowLeft"
        ? (index + last) % OWNERSHIP_SCOPES.length
        : key === "Home"
          ? 0
          : key === "End"
            ? last
            : -1;
  return OWNERSHIP_SCOPES[target]?.id ?? null;
}

/** Shared `All | Yours | Shared with you` scope tabs with full ARIA roving-tabindex navigation. */
export function OwnershipTabs({
  value,
  onChange,
  ariaLabel = "Filter by ownership",
}: OwnershipTabsProps) {
  return (
    <div className="own-tabs" role="tablist" aria-label={ariaLabel}>
      {OWNERSHIP_SCOPES.map((s) => (
        <button
          key={s.id}
          type="button"
          role="tab"
          aria-selected={value === s.id}
          tabIndex={value === s.id ? 0 : -1}
          className="own-tab"
          onClick={() => onChange(s.id)}
          onKeyDown={(event) => {
            const next = nextOwnershipScope(value, event.key);
            if (!next) return;
            event.preventDefault();
            onChange(next);
            const list = event.currentTarget.parentElement;
            const nextIndex = OWNERSHIP_SCOPES.findIndex((item) => item.id === next);
            const buttons = list?.querySelectorAll<HTMLButtonElement>('[role="tab"]');
            buttons?.[nextIndex]?.focus();
          }}
        >
          {s.label}
        </button>
      ))}
    </div>
  );
}
