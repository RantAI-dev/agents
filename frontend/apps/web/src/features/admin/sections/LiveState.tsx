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

export function LiveState<T>({
  resource,
  icon,
  what,
}: {
  resource: Resource<T>;
  icon: IconName;
  what: string;
}) {
  if (resource.kind === "loading") {
    return <p className="adm-live">Loading {what}…</p>;
  }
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
