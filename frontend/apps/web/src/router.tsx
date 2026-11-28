import { createRootRoute, createRoute, createRouter } from "@tanstack/react-router";
import { AdminRoute } from "./routes/admin";
import { IndexRoute } from "./routes/index";
import { LoginRoute } from "./routes/login";
import { RootLayout } from "./routes/root";

const rootRoute = createRootRoute({ component: RootLayout });

const routeTree = rootRoute.addChildren([
  createRoute({ getParentRoute: () => rootRoute, path: "/", component: IndexRoute }),
  createRoute({ getParentRoute: () => rootRoute, path: "/login", component: LoginRoute }),
  createRoute({ getParentRoute: () => rootRoute, path: "/admin", component: AdminRoute }),
]);

export const router = createRouter({ routeTree });

declare module "@tanstack/react-router" {
  interface Register {
    router: typeof router;
  }
}
