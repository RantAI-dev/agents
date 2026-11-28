import "@rantai/ui/styles.css";
import "./styles/shell.css";
import "./styles/settings.css";
import "./styles/login.css";
import "./styles/admin.css";
import "./styles/thread.css";
import { RouterProvider } from "@tanstack/react-router";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { router } from "./router";

const container = document.getElementById("root");
if (container) {
  createRoot(container).render(
    <StrictMode>
      <RouterProvider router={router} />
    </StrictMode>,
  );
}
