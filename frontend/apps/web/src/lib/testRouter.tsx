import {
  RouterContextProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import type { ReactNode } from "react";
import { adminSearch } from "../features/admin/sections";

/** Router context for rendering components that use `<Link>` in tests, without the app shell. */
export function inTestRouter(node: ReactNode, path = "/admin"): ReactNode {
  const root = createRootRoute();
  const tree = root.addChildren([
    createRoute({ getParentRoute: () => root, path: "/" }),
    createRoute({ getParentRoute: () => root, path: "/admin", validateSearch: adminSearch }),
  ]);
  const router = createRouter({
    routeTree: tree,
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  return <RouterContextProvider router={router}>{node}</RouterContextProvider>;
}
