import { createApiClient } from "@rantai/api-client";
import { tokens } from "@rantai/ui";
import {
  Outlet,
  RouterProvider,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import { StrictMode, useEffect, useState } from "react";
import { createRoot } from "react-dom/client";

const client = createApiClient({
  baseUrl: "",
  fetch: (input, init) => globalThis.fetch(input, init),
  includeCredentials: true,
});

function RootLayout() {
  return (
    <div
      style={{
        minHeight: "100vh",
        background: tokens.color.dark.bgBase,
        color: tokens.color.dark.textPrimary,
        fontFamily: tokens.typography.sans,
        padding: "2rem",
      }}
    >
      <Outlet />
    </div>
  );
}

function HomePage() {
  const [status, setStatus] = useState<string>("checking...");

  useEffect(() => {
    let active = true;
    void client.GET("/v1/health").then((res) => {
      if (!active) return;
      if (res.data) {
        setStatus(`${res.data.status} · ${res.data.edition} · v${res.data.version}`);
      } else {
        setStatus("offline");
      }
    });
    return () => {
      active = false;
    };
  }, []);

  return (
    <main style={{ maxWidth: 640, margin: "4rem auto" }}>
      <h1 style={{ fontFamily: tokens.typography.serif, fontWeight: 400, marginBottom: "0.5rem" }}>
        RantAI Agents
      </h1>
      <p style={{ color: tokens.color.dark.textSecondary }}>
        Workspace foundation ready · API status: <strong>{status}</strong>
      </p>
    </main>
  );
}

const rootRoute = createRootRoute({ component: RootLayout });
const indexRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/",
  component: HomePage,
});
const routeTree = rootRoute.addChildren([indexRoute]);
const router = createRouter({ routeTree });

declare module "@tanstack/react-router" {
  interface Register {
    router: typeof router;
  }
}

const container = document.getElementById("root");
if (container) {
  createRoot(container).render(
    <StrictMode>
      <RouterProvider router={router} />
    </StrictMode>,
  );
}
