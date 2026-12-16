import { createRootRoute, createRoute, createRouter } from "@tanstack/react-router";
import { adminSearch } from "./features/admin/sections";
import { AdminRoute } from "./routes/admin";
import { IndexRoute } from "./routes/index";
import { LandingRoute } from "./routes/landing";
import { LoginRoute } from "./routes/login";
import { ReviewRoute } from "./routes/review";
import { RootLayout } from "./routes/root";

const rootRoute = createRootRoute({ component: RootLayout });

const workspaceLayout = createRoute({
  getParentRoute: () => rootRoute,
  id: "_workspace",
  component: IndexRoute,
});

const emptyLeaf = () => null;

const routeTree = rootRoute.addChildren([
  workspaceLayout.addChildren([
    createRoute({ getParentRoute: () => workspaceLayout, path: "/", component: emptyLeaf }),
    createRoute({
      getParentRoute: () => workspaceLayout,
      path: "/chat/$chatId",
      component: emptyLeaf,
    }),
    createRoute({ getParentRoute: () => workspaceLayout, path: "/search", component: emptyLeaf }),
    createRoute({ getParentRoute: () => workspaceLayout, path: "/projects", component: emptyLeaf }),
    createRoute({
      getParentRoute: () => workspaceLayout,
      path: "/projects/$projectId",
      component: emptyLeaf,
    }),
    createRoute({ getParentRoute: () => workspaceLayout, path: "/agents", component: emptyLeaf }),
    createRoute({ getParentRoute: () => workspaceLayout, path: "/prisms", component: emptyLeaf }),
    createRoute({
      getParentRoute: () => workspaceLayout,
      path: "/prisms/$prismId",
      component: emptyLeaf,
    }),
    createRoute({ getParentRoute: () => workspaceLayout, path: "/tools", component: emptyLeaf }),
    createRoute({
      getParentRoute: () => workspaceLayout,
      path: "/knowledge",
      component: emptyLeaf,
    }),
    createRoute({
      getParentRoute: () => workspaceLayout,
      path: "/knowledge/$kbId",
      component: emptyLeaf,
    }),
    createRoute({
      getParentRoute: () => workspaceLayout,
      path: "/knowledge/$kbId/$docId",
      component: emptyLeaf,
    }),
  ]),
  createRoute({ getParentRoute: () => rootRoute, path: "/landing", component: LandingRoute }),
  createRoute({ getParentRoute: () => rootRoute, path: "/login", component: LoginRoute }),
  createRoute({ getParentRoute: () => rootRoute, path: "/review", component: ReviewRoute }),
  createRoute({
    getParentRoute: () => rootRoute,
    path: "/admin",
    validateSearch: adminSearch,
    component: AdminRoute,
  }),
]);

export const router = createRouter({ routeTree });

declare module "@tanstack/react-router" {
  interface Register {
    router: typeof router;
  }
}
