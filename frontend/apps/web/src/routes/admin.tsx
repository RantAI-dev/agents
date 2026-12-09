import { getRouteApi } from "@tanstack/react-router";
import { AdminConsole } from "../features/admin/AdminConsole";

const adminRoute = getRouteApi("/admin");

export function AdminRoute() {
  const { section } = adminRoute.useSearch();
  return <AdminConsole section={section ?? "overview"} />;
}
