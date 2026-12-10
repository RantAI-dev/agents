import { getRouteApi } from "@tanstack/react-router";
import { AdminConsole } from "../features/admin/AdminConsole";

const adminRoute = getRouteApi("/admin");

export function AdminRoute() {
  const { section, agentId } = adminRoute.useSearch();
  return <AdminConsole section={section ?? "overview"} {...(agentId ? { agentId } : {})} />;
}
