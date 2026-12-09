import { EmptyState, type IconName } from "@rantai/ui";
import { type Resource, failureCopy } from "../../../lib/resource";

/** Shared loading / no-access / unavailable states for live admin tables. */
export function NoAccess({ icon, what }: { icon: IconName; what: string }) {
  return (
    <EmptyState
      icon={icon}
      title={`You can't view ${what}`}
      description="Ask an organization admin to add this permission to your role."
    />
  );
}

const SKELETON_ROWS = ["first", "second", "third", "fourth", "fifth"] as const;

/** Calm placeholder rows while live data loads; the pulse stops under reduced motion. */
export function Skeleton({ what, rows = 3 }: { what: string; rows?: number }) {
  return (
    <div className="adm-skel" aria-busy="true" aria-label={`Loading ${what}`}>
      {SKELETON_ROWS.slice(0, rows).map((row) => (
        <span key={row} />
      ))}
    </div>
  );
}

export function LiveState<T>({
  resource,
  icon,
  what,
}: {
  resource: Resource<T>;
  icon: IconName;
  what: string;
}) {
  if (resource.kind === "loading") return <Skeleton what={what} />;
  if (resource.kind === "error") {
    if (resource.reason === "forbidden") return <NoAccess icon={icon} what={what} />;
    return (
      <EmptyState
        icon={icon}
        title={`${what[0]?.toUpperCase() ?? ""}${what.slice(1)} aren't available`}
        description={failureCopy(resource.reason)}
      />
    );
  }
  return null;
}
