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

/** Shared `All | Yours | Shared with you` top scope tabs across Agents, Prisms, Projects & Tools. */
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
          className="own-tab"
          onClick={() => onChange(s.id)}
        >
          {s.label}
        </button>
      ))}
    </div>
  );
}
